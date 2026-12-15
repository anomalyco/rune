//! Deterministic unit tests for bounded typography string interning (`Family` and `TextStyle`).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

use super::intern::{InternCap, InternPool};
use super::{Family, MAX_INTERNED_BYTES, MAX_INTERNED_STRINGS, TextStyle, interned_bytes};

fn alloc_from(
    table: &'static [&'static str],
    allocs: &AtomicUsize,
    s: &str,
) -> &'static str {
    allocs.fetch_add(1, Ordering::Relaxed);
    table
        .iter()
        .copied()
        .find(|&candidate| candidate == s)
        .unwrap_or_else(|| panic!("unexpected test intern allocation: {s:?}"))
}

#[test]
fn pool_deduplicates_with_identical_pointer_and_single_allocation() {
    const NAMES: &[&str] = &["Inter", "JetBrains Mono"];
    let pool = InternPool::new(8, 128);
    let allocs = AtomicUsize::new(0);

    let first_input = String::from("Inter");
    let a = pool
        .try_intern_with(&first_input, |s| alloc_from(NAMES, &allocs, s))
        .expect("intern Inter");
    let second_input = String::from("Inter");
    let b = pool
        .try_intern_with(&second_input, |s| alloc_from(NAMES, &allocs, s))
        .expect("re-intern Inter");

    assert_eq!(a, "Inter");
    assert!(std::ptr::eq(a, b));
    assert_eq!(allocs.load(Ordering::Relaxed), 1);

    let real_pool = InternPool::new(8, 128);
    let owned_1 = String::from("Iosevka");
    let owned_2 = String::from("Iosevka");
    let x = real_pool.try_intern(&owned_1).expect("intern owned 1");
    let y = real_pool.try_intern(&owned_2).expect("intern owned 2");
    assert_eq!(x, "Iosevka");
    assert!(std::ptr::eq(x, y));
    assert_eq!(real_pool.len(), 1);
    assert_eq!(real_pool.utf8_bytes(), "Iosevka".len());
}

#[test]
fn empty_string_and_whitespace_family_skip_allocation() {
    let pool = InternPool::new(0, 0);
    let allocs = AtomicUsize::new(0);

    let empty = pool
        .try_intern_with("", |s| alloc_from(&[], &allocs, s))
        .expect("empty string fast path");
    assert_eq!(empty, "");
    assert_eq!(allocs.load(Ordering::Relaxed), 0);
    assert_eq!(pool.len(), 0);
    assert_eq!(pool.retained_bytes(), 0);

    assert_eq!(Family::try_intern(""), Some(Family::Sans));
    assert_eq!(Family::try_intern("   \t\r\n  "), Some(Family::Sans));
    assert_eq!(Family::intern(""), Family::Sans);
    assert_eq!(Family::intern("  "), Family::Sans);

    let style = TextStyle::new(14.0, 500.0);
    assert_eq!(style.try_intern_features(""), Some(style.features("")));
    assert_eq!(style.try_intern_variations(""), Some(style.variations("")));
}

#[test]
fn pool_enforces_entry_cap_while_preserving_existing_hits() {
    const NAMES: &[&str] = &["f0", "f1", "f2"];
    let pool = InternPool::new(3, 1024);
    let allocs = AtomicUsize::new(0);

    let mut interned = Vec::new();
    for &name in NAMES {
        let owned = String::from(name);
        let s = pool
            .try_intern_with(&owned, |x| alloc_from(NAMES, &allocs, x))
            .expect("intern within entry cap");
        interned.push(s);
    }
    assert_eq!(allocs.load(Ordering::Relaxed), 3);
    assert_eq!(pool.len(), 3);

    assert_eq!(
        pool.try_intern_with("f3", |x| alloc_from(&[], &allocs, x)),
        Err(InternCap::Entries)
    );
    assert_eq!(allocs.load(Ordering::Relaxed), 3);

    for (name, expected) in NAMES.iter().zip(interned.iter()) {
        let owned = String::from(*name);
        let hit = pool
            .try_intern_with(&owned, |x| alloc_from(&[], &allocs, x))
            .expect("existing entry still hits when full");
        assert!(std::ptr::eq(hit, *expected));
    }
    assert_eq!(
        pool.try_intern_with("", |x| alloc_from(&[], &allocs, x)),
        Ok("")
    );
    assert_eq!(allocs.load(Ordering::Relaxed), 3);
}

#[test]
fn pool_enforces_byte_cap_while_preserving_existing_hits() {
    const NAMES: &[&str] = &["abcd", "efgh"];
    let pool = InternPool::new(16, 8);
    let allocs = AtomicUsize::new(0);

    let a = pool
        .try_intern_with("abcd", |x| alloc_from(NAMES, &allocs, x))
        .expect("first 4 bytes");
    let b = pool
        .try_intern_with("efgh", |x| alloc_from(NAMES, &allocs, x))
        .expect("next 4 bytes hit exact cap");
    assert_eq!(allocs.load(Ordering::Relaxed), 2);
    assert_eq!(pool.utf8_bytes(), 8);

    assert_eq!(
        pool.try_intern_with("x", |x| alloc_from(&[], &allocs, x)),
        Err(InternCap::Bytes)
    );
    assert_eq!(
        pool.try_intern_with("0123456789", |x| alloc_from(&[], &allocs, x)),
        Err(InternCap::Bytes)
    );
    assert_eq!(allocs.load(Ordering::Relaxed), 2);

    let a2 = pool
        .try_intern_with("abcd", |x| alloc_from(&[], &allocs, x))
        .expect("existing abcd still hits");
    let b2 = pool
        .try_intern_with("efgh", |x| alloc_from(&[], &allocs, x))
        .expect("existing efgh still hits");
    assert!(std::ptr::eq(a, a2));
    assert!(std::ptr::eq(b, b2));
    assert_eq!(allocs.load(Ordering::Relaxed), 2);
}

#[test]
fn pool_checked_add_prevents_usize_max_overflow() {
    const NAMES: &[&str] = &["ab"];
    let pool = InternPool::new(16, usize::MAX);
    let allocs = AtomicUsize::new(0);

    pool.set_bytes_for_test(usize::MAX - 2);
    assert_eq!(
        pool.try_intern_with("abcd", |x| alloc_from(&[], &allocs, x)),
        Err(InternCap::Bytes)
    );
    assert_eq!(allocs.load(Ordering::Relaxed), 0);
    assert_eq!(pool.utf8_bytes(), usize::MAX - 2);

    let fit = pool
        .try_intern_with("ab", |x| alloc_from(NAMES, &allocs, x))
        .expect("exact fit at usize::MAX");
    assert_eq!(fit, "ab");
    assert_eq!(allocs.load(Ordering::Relaxed), 1);
    assert_eq!(pool.utf8_bytes(), usize::MAX);
    assert_eq!(pool.retained_bytes(), usize::MAX);
}

#[test]
fn pool_recovers_after_allocator_panic_without_poisoning() {
    const NAMES: &[&str] = &["safe"];
    let pool = InternPool::new(8, 128);
    let allocs = AtomicUsize::new(0);

    let panicked = catch_unwind(AssertUnwindSafe(|| {
        let res = pool.try_intern_with("boom", |_| panic!("simulated allocator panic"));
        unreachable!("expected panic before returning {res:?}");
    }));
    assert!(panicked.is_err());

    let recovered = pool
        .try_intern_with("safe", |x| alloc_from(NAMES, &allocs, x))
        .expect("pool remains usable after poison");
    assert_eq!(recovered, "safe");
    assert_eq!(pool.len(), 1);
    assert_eq!(pool.utf8_bytes(), 4);
}

#[test]
fn pool_multithreaded_contention_returns_identical_pointers() {
    const THREADS: usize = 8;
    const NAMES: &[&str] = &[
        "Inter",
        "IBM Plex Sans",
        "JetBrains Mono",
        "Fira Code",
        "SF Pro",
        "Segoe UI",
        "'tnum' 1",
        "'ss01' 1, 'tnum' 1",
        "'opsz' 14, 'wght' 500",
        "'cv01' 1",
        "'liga' 0",
        "'zero' 1",
    ];

    let pool = Arc::new(InternPool::new(64, 4096));
    let allocs = Arc::new(AtomicUsize::new(0));
    let barrier = Arc::new(Barrier::new(THREADS));

    let handles: Vec<_> = (0..THREADS)
        .map(|tid| {
            let pool = Arc::clone(&pool);
            let allocs = Arc::clone(&allocs);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                let mut seen = vec![""; NAMES.len()];
                barrier.wait();
                for round in 0..8 {
                    for i in 0..NAMES.len() {
                        let idx = (i + tid + round) % NAMES.len();
                        let owned = String::from(NAMES[idx]);
                        let interned = pool
                            .try_intern_with(&owned, |x| alloc_from(NAMES, &allocs, x))
                            .expect("contention intern succeeds");
                        if round == 0 {
                            seen[idx] = interned;
                        } else {
                            assert!(std::ptr::eq(seen[idx], interned));
                        }
                    }
                }
                seen
            })
        })
        .collect();

    let results: Vec<Vec<&'static str>> = handles
        .into_iter()
        .map(|h| h.join().expect("worker thread completed"))
        .collect();

    assert_eq!(allocs.load(Ordering::Relaxed), NAMES.len());
    assert_eq!(pool.len(), NAMES.len());
    for worker in &results[1..] {
        for (a, b) in results[0].iter().zip(worker.iter()) {
            assert!(std::ptr::eq(*a, *b));
        }
    }
}

#[test]
fn retained_bytes_accounts_for_utf8_and_table_capacity() {
    const NAMES: &[&str] = &["Inter", "'tnum' 1"];
    let pool = InternPool::new(8, 256);
    let allocs = AtomicUsize::new(0);

    assert_eq!(pool.retained_bytes(), 0);
    assert_eq!(MAX_INTERNED_STRINGS, 512);
    assert_eq!(MAX_INTERNED_BYTES, 32 * 1024);

    let a = pool
        .try_intern_with("Inter", |x| alloc_from(NAMES, &allocs, x))
        .expect("intern Inter");
    let b = pool
        .try_intern_with("'tnum' 1", |x| alloc_from(NAMES, &allocs, x))
        .expect("intern tnum");
    assert_eq!((a, b), ("Inter", "'tnum' 1"));

    let expected_utf8 = "Inter".len() + "'tnum' 1".len();
    let expected_total =
        expected_utf8 + pool.capacity() * (std::mem::size_of::<&'static str>() + 1);
    assert_eq!(pool.utf8_bytes(), expected_utf8);
    assert_eq!(pool.retained_bytes(), expected_total);
    assert!(pool.retained_bytes() > expected_utf8);
}

#[test]
fn family_and_text_style_intern_apis_and_saturation_fallbacks() {
    let f1 = Family::intern(&String::from("Inter Display"));
    let f2 = Family::try_intern(&String::from("Inter Display")).expect("intern family");
    match (f1, f2) {
        (Family::Named(a), Family::Named(b)) => {
            assert_eq!(a, "Inter Display");
            assert!(std::ptr::eq(a, b));
        }
        other => panic!("expected Family::Named pair, got {other:?}"),
    }

    let base = TextStyle::new(15.0, 600.0)
        .features("'liga' 0")
        .variations("'wght' 600");
    let s1 = base.intern_features(&String::from("'ss01' 1, 'tnum' 1"));
    let s2 = base
        .try_intern_features(&String::from("'ss01' 1, 'tnum' 1"))
        .expect("intern features");
    assert_eq!(s1.features, "'ss01' 1, 'tnum' 1");
    assert!(std::ptr::eq(s1.features, s2.features));
    assert_eq!(s1.size, 15.0);
    assert_eq!(s1.weight, 600.0);

    let v1 = base.intern_variations(&String::from("'opsz' 15, 'wght' 600"));
    let v2 = base
        .try_intern_variations(&String::from("'opsz' 15, 'wght' 600"))
        .expect("intern variations");
    assert_eq!(v1.variations, "'opsz' 15, 'wght' 600");
    assert!(std::ptr::eq(v1.variations, v2.variations));
    assert!(interned_bytes() > 0);

    let oversized = "x".repeat(MAX_INTERNED_BYTES + 1);
    assert_eq!(Family::try_intern(&oversized), None);
    assert_eq!(Family::intern(&oversized), Family::Sans);
    assert_eq!(base.try_intern_features(&oversized), None);
    assert_eq!(base.intern_features(&oversized), base.features(""));
    assert_eq!(base.try_intern_variations(&oversized), None);
    assert_eq!(base.intern_variations(&oversized), base.variations(""));
}
