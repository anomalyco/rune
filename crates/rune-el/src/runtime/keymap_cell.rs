use std::cell::{Cell, RefCell};
use std::rc::Rc;
use crate::el::KeymapSnapshot;

/// `CxCore` tracked-read bit: view queried action availability, active key context, or shortcut label.
#[doc(hidden)] pub const KEYMAP_READ_CONTEXT: u8 = 1 << 0;
/// `CxCore` tracked-read bit: view queried pending multi-keystroke chord sequence.
#[doc(hidden)] pub const KEYMAP_READ_PENDING: u8 = 1 << 1;

/// Shared per-window channel handed to [`cx::CxCore`] so view queries read the latest snapshot
/// and record tracked invalidation bits without expanding `Measured` across every commit pass.
#[derive(Default)]
#[doc(hidden)] pub struct KeymapCxCell {
    snapshot: RefCell<Option<Rc<KeymapSnapshot>>>,
    read_mask: Cell<u8>,
}

impl KeymapCxCell {
    #[inline]
    #[doc(hidden)] pub fn begin_view(&self, snapshot: Option<Rc<KeymapSnapshot>>) {
        *self.snapshot.borrow_mut() = snapshot;
        self.read_mask.set(0);
    }

    #[inline]
    #[doc(hidden)] pub fn note_read(&self, bits: u8) {
        self.read_mask.set(self.read_mask.get() | bits);
    }

    #[inline]
    #[doc(hidden)] pub fn read_mask(&self) -> u8 {
        self.read_mask.get()
    }

    #[inline]
    #[doc(hidden)] pub fn snapshot(&self) -> Option<Rc<KeymapSnapshot>> {
        self.snapshot.borrow().clone()
    }

    #[inline]
    #[doc(hidden)] pub fn with_snapshot<R>(&self, f: impl FnOnce(Option<&KeymapSnapshot>) -> R) -> R {
        let borrow = self.snapshot.borrow();
        f(borrow.as_deref())
    }
}
