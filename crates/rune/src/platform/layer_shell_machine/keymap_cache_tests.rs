use std::cell::Cell;
use std::sync::Arc;

use super::KeymapCache;

#[derive(Debug, PartialEq, Eq)]
struct FakeKeymap {
    text: String,
    compile_id: usize,
}

#[test]
fn reuses_cached_entry_for_same_payload_and_replaces_on_layout_change() {
    let mut cache: KeymapCache<Arc<FakeKeymap>> = KeymapCache::new();
    let compiles = Cell::new(0usize);
    let mut compile = |text: String| -> Option<Arc<FakeKeymap>> {
        let id = compiles.get() + 1;
        compiles.set(id);
        Some(Arc::new(FakeKeymap { text, compile_id: id }))
    };

    let us_payload = "xkb_keymap { layout = us; };";
    let first = cache.get_or_compile(us_payload.to_owned(), &mut compile).expect("first compile");
    let second = cache.get_or_compile(us_payload.to_owned(), &mut compile).expect("cache hit");
    assert_eq!(compiles.get(), 1, "identical payload must reuse the cached keymap");
    assert!(Arc::ptr_eq(&first, &second), "cache hit must return a clone of the same handle");

    // Different payload with the exact same byte length must still invalidate the cache.
    let de_payload = "xkb_keymap { layout = de; };";
    assert_eq!(us_payload.len(), de_payload.len());
    let first_weak = Arc::downgrade(&first);
    drop(first);
    drop(second);
    assert!(first_weak.upgrade().is_some(), "cache retains the active keymap while idle");

    let de_first = cache.get_or_compile(de_payload.to_owned(), &mut compile).expect("layout switch");
    assert_eq!(compiles.get(), 2, "new payload of same length must recompile");
    assert_eq!(de_first.text, de_payload);
    assert!(first_weak.upgrade().is_none(), "replacing the entry must release the old keymap");

    let de_second = cache.get_or_compile(de_payload.to_owned(), &mut compile).expect("new cache hit");
    assert_eq!(compiles.get(), 2, "repeated new layout must hit the updated entry");
    assert!(Arc::ptr_eq(&de_first, &de_second));

    // Different byte length also invalidates and replaces cleanly.
    let fr_payload = "xkb_keymap { layout = fr_azerty; };";
    let fr = cache.get_or_compile(fr_payload.to_owned(), &mut compile).expect("different length");
    assert_eq!(compiles.get(), 3);
    assert_eq!(fr.text, fr_payload);

    // Bounded to one entry: switching back to an earlier payload recompiles.
    let us_again = cache.get_or_compile(us_payload.to_owned(), &mut compile).expect("evicted payload");
    assert_eq!(compiles.get(), 4);
    assert_eq!(us_again.text, us_payload);
}

#[test]
fn failed_compile_returns_none_and_preserves_cached_entry() {
    let mut cache: KeymapCache<Arc<FakeKeymap>> = KeymapCache::new();
    let compiles = Cell::new(0usize);

    let first = cache
        .get_or_compile("valid_layout".to_owned(), |text| {
            compiles.set(compiles.get() + 1);
            Some(Arc::new(FakeKeymap { text, compile_id: compiles.get() }))
        })
        .expect("initial valid keymap");
    assert_eq!(compiles.get(), 1);

    let failed = cache.get_or_compile("corrupt_layout".to_owned(), |_| {
        compiles.set(compiles.get() + 1);
        None
    });
    assert!(failed.is_none());
    assert_eq!(compiles.get(), 2);

    // The previous valid entry must remain cached and usable without recompiling.
    let after_fail = cache
        .get_or_compile("valid_layout".to_owned(), |_| panic!("must reuse preserved cache entry"))
        .expect("preserved cache hit");
    assert!(Arc::ptr_eq(&first, &after_fail));
    assert_eq!(compiles.get(), 2);

    // Explicit clear drops the entry so the next request compiles again.
    let weak = Arc::downgrade(&first);
    drop(first);
    drop(after_fail);
    cache.clear();
    assert!(weak.upgrade().is_none());

    let rebuilt = cache
        .get_or_compile("valid_layout".to_owned(), |text| {
            compiles.set(compiles.get() + 1);
            Some(Arc::new(FakeKeymap { text, compile_id: compiles.get() }))
        })
        .expect("rebuilt after clear");
    assert_eq!((rebuilt.compile_id, compiles.get()), (3, 3));
}
