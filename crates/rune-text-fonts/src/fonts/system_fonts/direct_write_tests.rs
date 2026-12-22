//! Thread-local DirectWrite collection rest and lazy repopulation tests (Windows).

use super::{DW_SLOT, family_files, rest};

#[test]
fn rest_releases_thread_local_direct_write_slot_and_repopulates_lazily() {
    std::thread::spawn(|| {
        // Fresh thread starts uninitialized; rest() must not eagerly initialize DirectWrite.
        assert!(DW_SLOT.with(|cell| cell.borrow().is_none()));
        rest();
        assert!(DW_SLOT.with(|cell| cell.borrow().is_none()));

        // Unavailable sentinel (`Some(None)`) is preserved across rest().
        DW_SLOT.with(|cell| *cell.borrow_mut() = Some(None));
        rest();
        assert!(DW_SLOT.with(|cell| matches!(*cell.borrow(), Some(None))));
        DW_SLOT.with(|cell| *cell.borrow_mut() = None);

        let first = family_files(&["Segoe UI", "Arial"]);
        let initialized = DW_SLOT.with(|cell| matches!(*cell.borrow(), Some(Some(_))));

        // Re-entrant rest() while the slot is borrowed skips without panicking.
        DW_SLOT.with(|cell| {
            let guard = cell.borrow();
            rest();
            assert_eq!(matches!(*guard, Some(Some(_))), initialized);
        });

        crate::fonts::system_fonts::rest_platform();
        if initialized {
            assert!(DW_SLOT.with(|cell| cell.borrow().is_none()));
        }
        rest();

        let second = family_files(&["Segoe UI", "Arial"]);
        assert_eq!(second, first);
        assert_eq!(DW_SLOT.with(|cell| matches!(*cell.borrow(), Some(Some(_)))), initialized);
        rest();
    })
    .join()
    .expect("direct_write rest test thread must not panic");
}
