use std::cell::RefCell;
use std::rc::Rc;

use super::{Tracked, is_recording, tracked_reads};

#[test]
fn tracked_clone_records_read_and_returns_independent_cell() {
    let mut src = Tracked::new(String::from("alpha"));
    let mut unrelated = Tracked::new(0u32);

    let (mut copy, reads) = tracked_reads(|| src.clone());
    assert_eq!(Tracked::untracked(&copy).as_str(), "alpha");
    assert_ne!(Tracked::id(&copy), Tracked::id(&src));
    assert_eq!(Tracked::version(&copy), 0);

    *unrelated = 1;
    assert!(!reads.changed(), "unrelated cell must not invalidate clone read");

    // Mutating the cloned cell must not invalidate subscribers of the original cell.
    let (_, copy_reads) = tracked_reads(|| copy.as_str().to_owned());
    *copy = String::from("copied");
    assert!(!reads.changed(), "mutating clone must not invalidate original's subscribers");
    assert!(copy_reads.changed(), "mutating clone must invalidate clone's own subscribers");

    // Mutating the original invalidates subscribers that cloned it, without touching the copy's.
    let (_, fresh_copy_reads) = tracked_reads(|| copy.as_str().to_owned());
    *src = String::from("beta");
    assert!(reads.changed(), "mutating original must invalidate scope that cloned it");
    assert!(
        !fresh_copy_reads.changed(),
        "mutating original must not invalidate clone's subscribers"
    );

    // Dropping the original also invalidates a scope that cloned it.
    let (_, drop_reads) = tracked_reads(|| src.clone());
    assert!(!drop_reads.changed());
    drop(src);
    assert!(drop_reads.changed(), "dropping original must invalidate scope that cloned it");
}

#[test]
fn tracked_derived_clone_records_reads_for_all_tracked_fields() {
    #[derive(Clone)]
    struct State {
        title: Tracked<String>,
        count: Tracked<u32>,
    }

    let mut state = State {
        title: Tracked::new(String::from("first")),
        count: Tracked::new(1),
    };

    let (mut cloned, title_reads) = tracked_reads(|| state.clone());
    assert_eq!(Tracked::untracked(&cloned.title).as_str(), "first");
    assert_eq!(*Tracked::untracked(&cloned.count), 1);

    // Mutating cloned struct fields does not invalidate subscribers of the original struct.
    *cloned.title = String::from("clone-title");
    *cloned.count = 99;
    assert!(!title_reads.changed());

    *state.title = String::from("second");
    assert!(title_reads.changed(), "derived Clone must record read on title field");

    let (_, count_reads) = tracked_reads(|| state.clone());
    assert!(!count_reads.changed());
    *state.count = 2;
    assert!(count_reads.changed(), "derived Clone must record read on count field");
}

#[test]
fn tracked_clone_invalidates_ad_hoc_and_computed_selectors() {
    // Ad-hoc Selector caching a cloned Tracked<T>.
    let cache = crate::Selector::new();
    let mut source = Tracked::new(10u32);

    let first = cache.get(|| source.clone());
    assert_eq!(*Tracked::untracked(&first), 10);
    let hit = cache.get(|| panic!("unchanged source should hit Selector cache"));
    assert!(Rc::ptr_eq(&first, &hit));

    *source = 20;
    let updated = cache.get(|| source.clone());
    assert_eq!(*Tracked::untracked(&updated), 20);
    assert!(!Rc::ptr_eq(&first, &updated));

    // Owned computed Selector cloning a Tracked<T>.
    let shared = Rc::new(RefCell::new(Tracked::new(String::from("v1"))));
    let src_ref = Rc::clone(&shared);
    let selector = crate::Selector::computed(move || {
        let cloned = src_ref.borrow().clone();
        Tracked::untracked(&cloned).clone()
    });
    assert_eq!(selector.read().as_str(), "v1");
    assert_eq!(selector.evaluations(), 1);
    assert!(!selector.is_dirty());
    assert_eq!(selector.read().as_str(), "v1");
    assert_eq!(selector.evaluations(), 1);

    **shared.borrow_mut() = String::from("v2");
    assert!(selector.is_dirty(), "mutating cloned source must dirty computed Selector");
    assert_eq!(selector.read().as_str(), "v2");
    assert_eq!(selector.evaluations(), 2);
}

#[test]
fn tracked_debug_fmt_remains_untracked() {
    let mut cell = Tracked::new(42u32);
    let (formatted, reads) = tracked_reads(|| format!("{cell:?}"));
    assert_eq!(formatted, "42");
    *cell = 99;
    assert!(!reads.changed(), "Debug::fmt must remain intentionally untracked");
}

#[test]
fn tracked_clone_outside_recording_scope_returns_fresh_cell() {
    assert!(!is_recording());
    let mut orig = Tracked::new(7u32);
    *orig = 8;
    assert_eq!(Tracked::version(&orig), 1);

    let cloned = orig.clone();
    assert_eq!(*Tracked::untracked(&cloned), 8);
    assert_eq!(Tracked::version(&cloned), 0);
    assert_ne!(Tracked::id(&orig), Tracked::id(&cloned));
}
