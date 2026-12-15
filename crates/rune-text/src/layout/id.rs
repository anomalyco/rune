//! Which layout an address belongs to, so a cache can key on a layout without holding it.
//!
//! A layout `Rc` can't be held by a cache of quads: a strong count stops `Rc::get_mut` from
//! re-breaking it in place, and a [`Weak`](std::rc::Weak) does too. Addresses alone are no
//! identity, since the allocator hands a freed layout's address to the next one. Each layout is
//! stamped with an id that only goes up: one is built, and one when one is re-broken in place,
//! so an id never describes a layout that came after it. The counter is the process's, so a
//! text system that replaces another never hands out an id the replaced one used.

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_core::HashMap;

use crate::{BrokenParagraph, TextSystem};

/// A layout's identity, from [`LayoutIds`].
#[doc(hidden)]
pub type LayoutId = u64;

/// Layouts stamped before the oldest lose theirs. A layout that outlives its stamp isn't copied
/// until it is built or re-broken again; ids are 16 bytes each.
const MAX_STAMPED: usize = 8 << 10;

/// Every id, from every text system: a replacing system's first layout is newer than the one it
/// replaced, so its id can't match a quad the old system drew.
static NEXT: AtomicU64 = AtomicU64::new(1);

fn address_of(layout: &BrokenParagraph) -> usize {
    // Strict provenance: the address alone, never a pointer-to-integer round trip.
    std::ptr::from_ref(layout).addr()
}

/// The ids of the layouts at the addresses they were built at.
#[derive(Default)]
pub(crate) struct LayoutIds {
    by_address: HashMap<usize, LayoutId>,
}

impl LayoutIds {
    /// A new id for `layout`, which is what the address holds from now on.
    pub(crate) fn build(&mut self, layout: &BrokenParagraph) -> LayoutId {
        self.stamp(address_of(layout))
    }

    /// Removes `layout`'s address stamp so scratch or unstamped layouts never churn `by_address`
    /// or inherit a freed layout's stale id when the allocator reuses its slot.
    pub(crate) fn forget(&mut self, layout: &BrokenParagraph) {
        if !self.by_address.is_empty() {
            self.by_address.remove(&address_of(layout));
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.by_address.len()
    }

    /// The id stamped for the layout at `layout`'s address, if the table still keeps it.
    ///
    /// A lookup never stamps: a layout whose stamp went misses its copy until it is built or
    /// re-broken again, and no lookup can push another live layout's id out.
    pub(crate) fn of(&self, layout: &BrokenParagraph) -> Option<LayoutId> {
        self.of_at(address_of(layout))
    }

    fn of_at(&self, address: usize) -> Option<LayoutId> {
        self.by_address.get(&address).copied()
    }

    fn stamp(&mut self, address: usize) -> LayoutId {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let at_cap = self.by_address.len() >= MAX_STAMPED;
        match self.by_address.entry(address) {
            std::collections::hash_map::Entry::Occupied(mut occ) => {
                *occ.get_mut() = id;
            }
            std::collections::hash_map::Entry::Vacant(vac) => {
                if !at_cap {
                    vac.insert(id);
                } else {
                    // The ids that have gone the longest without a build go first. Ids are unique
                    // (one counter), so the O(n) median select picks the same cutoff a full sort did.
                    let mut ids: Vec<LayoutId> = self.by_address.values().copied().collect();
                    let mid = ids.len() / 2;
                    let cutoff = *ids.select_nth_unstable(mid).1;
                    self.by_address.retain(|_, id| *id >= cutoff);
                    self.by_address.insert(address, id);
                }
            }
        }
        id
    }
}

/// The id of the layout a cache can key on without holding it.
impl TextSystem {
    #[doc(hidden)]
    pub fn layout_id(&self, layout: &Rc<BrokenParagraph>) -> Option<LayoutId> {
        self.layout_ids.of(layout)
    }

    /// Stamps `layout`'s address again, as a build there would, for a test that gives a freed
    /// layout's address to a new one.
    #[doc(hidden)]
    pub fn restamp_for_test(&mut self, layout: &Rc<BrokenParagraph>) {
        self.layout_ids.stamp(address_of(layout));
    }

    /// Drops `layout`'s id, as the table's bound does to the oldest stamps.
    #[doc(hidden)]
    pub fn forget_stamp_for_test(&mut self, layout: &Rc<BrokenParagraph>) {
        self.layout_ids.by_address.remove(&address_of(layout));
    }
}

#[cfg(test)]
#[path = "id_tests.rs"]
mod tests;
