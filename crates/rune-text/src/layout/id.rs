//! Inline monotonic identity on [`BrokenParagraph`], so a cache can key on a layout without
//! holding an `Rc` or probing an address-keyed `HashMap`.
//!
//! A layout `Rc` can't be held by a cache of quads: a strong count stops `Rc::get_mut` from
//! re-breaking it in place, and a [`Weak`](std::rc::Weak) does too. Each cached or re-broken
//! layout is stamped inline with a process-wide monotonic id (`0` = unstamped), so an id never
//! describes a layout that came after it, never aliases a reused heap address, and survives for
//! the layout's full lifetime with zero table eviction.

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{BrokenParagraph, TextSystem};

/// A layout's monotonic identity, stored inline on [`BrokenParagraph`].
#[doc(hidden)]
pub type LayoutId = u64;

/// Process-wide monotonic counter starting at `1` (`0` denotes an unstamped layout).
static NEXT: AtomicU64 = AtomicU64::new(1);

/// Stamps `layout` inline with a fresh monotonic [`LayoutId`].
#[inline]
pub(crate) fn stamp(layout: &BrokenParagraph) -> LayoutId {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    layout.layout_id.set(id);
    id
}

/// Clears `layout`'s inline stamp (`0`), used for unstamped / scratch layouts.
#[inline]
pub(crate) fn forget(layout: &BrokenParagraph) {
    layout.layout_id.set(0);
}

/// Returns `layout`'s inline [`LayoutId`], if stamped.
#[inline]
pub(crate) fn of(layout: &BrokenParagraph) -> Option<LayoutId> {
    let id = layout.layout_id.get();
    (id != 0).then_some(id)
}

/// The id of the layout a cache can key on without holding it.
impl TextSystem {
    #[doc(hidden)]
    #[inline]
    pub fn layout_id(&self, layout: &Rc<BrokenParagraph>) -> Option<LayoutId> {
        of(layout)
    }

    /// Stamps `layout` inline with a fresh monotonic [`LayoutId`] if it is currently unstamped.
    #[doc(hidden)]
    #[inline]
    pub fn ensure_layout_id(&self, layout: &Rc<BrokenParagraph>) {
        if of(layout).is_none() {
            stamp(layout);
        }
    }

    /// Stamps `layout` again, as a fresh build or in-place re-break would.
    #[doc(hidden)]
    pub fn restamp_for_test(&mut self, layout: &Rc<BrokenParagraph>) {
        stamp(layout);
    }

    /// Clears `layout`'s inline stamp, simulating an unstamped layout.
    #[doc(hidden)]
    pub fn forget_stamp_for_test(&mut self, layout: &Rc<BrokenParagraph>) {
        forget(layout);
    }
}

#[cfg(test)]
#[path = "id_tests.rs"]
mod tests;
