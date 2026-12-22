//! Unit tests for `webgpu/cache.rs` (`BoundedStrCache` flat slab, SipHash open addressing,
//! tombstone-free backward-shift deletion, exact FIFO eviction, and `Drop` / panic invariants).

use core::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use super::{
    BoundedStrCache, CacheStorage, MAX_STR_CACHE_BYTES, MAX_STR_CACHE_ENTRIES,
    STR_CACHE_BUCKET_MASK, STR_CACHE_BUCKETS, STR_CACHE_EMPTY, STR_CACHE_SLAB_BYTES,
};

struct TrackDrop {
    id: usize,
    log: Rc<RefCell<Vec<usize>>>,
}

impl Drop for TrackDrop {
    fn drop(&mut self) {
        self.log.borrow_mut().push(self.id);
    }
}

fn assert_storage_invariants<V>(storage: &CacheStorage<V>) {
    let len = storage.values.len();
    assert!(len <= MAX_STR_CACHE_ENTRIES);
    assert_eq!(storage.key_slab.len(), STR_CACHE_SLAB_BYTES);
    assert!(storage.next_evict < MAX_STR_CACHE_ENTRIES);

    let mut seen = [false; MAX_STR_CACHE_ENTRIES];
    let mut occupied = 0usize;
    let mut empty = 0usize;
    for &entry in &storage.buckets {
        if entry == STR_CACHE_EMPTY {
            empty += 1;
            continue;
        }
        let slot = usize::from(entry);
        assert!(slot < len, "out-of-range slot {slot} (len={len})");
        assert!(!seen[slot], "duplicate bucket reference to slot {slot}");
        seen[slot] = true;
        occupied += 1;
    }
    assert_eq!((occupied, empty), (len, STR_CACHE_BUCKETS - len));

    for slot in 0..len {
        assert!(seen[slot], "live slot {slot} missing from bucket table");
        assert!(usize::from(storage.key_lens[slot]) <= MAX_STR_CACHE_BYTES);
        let ideal = (storage.key_hashes[slot] as usize) & STR_CACHE_BUCKET_MASK;
        let target = slot as u8;
        let mut idx = ideal;
        let mut found = false;
        for _ in 0..STR_CACHE_BUCKETS {
            let entry = storage.buckets[idx];
            assert_ne!(entry, STR_CACHE_EMPTY, "gap between ideal {ideal} and slot {slot}");
            if entry == target {
                found = true;
                break;
            }
            idx = (idx + 1) & STR_CACHE_BUCKET_MASK;
        }
        assert!(found, "live slot {slot} unreachable from ideal {ideal}");
    }
}

fn assert_cache_invariants<V>(cache: &BoundedStrCache<V>) {
    if let Some(storage) = cache.storage.as_deref() {
        assert_storage_invariants(storage);
    }
}

#[test]
fn empty_cache_is_lazy_and_oversize_bypass_does_not_allocate() {
    assert_eq!(core::mem::size_of::<BoundedStrCache<usize>>(), core::mem::size_of::<usize>());
    let mut cache = BoundedStrCache::<usize>::new();
    assert!(cache.storage.is_none());
    assert_eq!((cache.len(), cache.total_key_bytes()), (0, 0));
    assert!(!cache.contains("") && !cache.contains("label"));

    let oversize = "z".repeat(MAX_STR_CACHE_BYTES + 1);
    let mut made = 0usize;
    for expected in [0usize, 1usize] {
        let got = cache.with_or_insert(
            &oversize,
            |s| {
                assert_eq!(s.len(), MAX_STR_CACHE_BYTES + 1);
                let id = made;
                made += 1;
                id
            },
            |&v| v,
        );
        assert_eq!(got, expected);
    }
    assert!(cache.storage.is_none());
    assert_eq!((cache.len(), cache.total_key_bytes()), (0, 0));
    assert!(!cache.contains(&oversize));
}

#[test]
fn empty_exact_64_byte_and_multibyte_utf8_keys_reuse_without_remake() {
    let mut cache = BoundedStrCache::<usize>::new();
    let ascii_64 = "a".repeat(MAX_STR_CACHE_BYTES);
    let ascii_65 = "a".repeat(MAX_STR_CACHE_BYTES + 1);
    let utf8_2b_64 = "\u{00E9}".repeat(MAX_STR_CACHE_BYTES / 2);
    let utf8_2b_65 = format!("{utf8_2b_64}x");
    let utf8_4b_64 = "\u{1F980}".repeat(MAX_STR_CACHE_BYTES / 4);
    let utf8_4b_65 = format!("{utf8_4b_64}x");
    let utf8_4b_68 = "\u{1F980}".repeat(MAX_STR_CACHE_BYTES / 4 + 1);
    assert_eq!((utf8_2b_64.len(), utf8_4b_64.len()), (MAX_STR_CACHE_BYTES, MAX_STR_CACHE_BYTES));

    let cached_keys = ["", ascii_64.as_str(), utf8_2b_64.as_str(), utf8_4b_64.as_str()];
    for (i, &key) in cached_keys.iter().enumerate() {
        assert_eq!(cache.with_or_insert(key, |_| i + 100, |&v| v), i + 100);
    }
    assert_eq!((cache.len(), cache.total_key_bytes()), (cached_keys.len(), MAX_STR_CACHE_BYTES * 3));
    assert_cache_invariants(&cache);

    for (i, &key) in cached_keys.iter().enumerate() {
        assert_eq!(
            cache.with_or_insert(key, |_| panic!("unexpected make on cache hit"), |&v| v),
            i + 100
        );
    }
    let oversized = [ascii_65.as_str(), utf8_2b_65.as_str(), utf8_4b_65.as_str(), utf8_4b_68.as_str()];
    for (i, &key) in oversized.iter().enumerate() {
        assert_eq!(cache.with_or_insert(key, |_| i + 500, |&v| v), i + 500);
        assert!(!cache.contains(key));
    }
    assert_eq!((cache.len(), cache.total_key_bytes()), (cached_keys.len(), MAX_STR_CACHE_BYTES * 3));
    assert_cache_invariants(&cache);
}

#[test]
fn fifo_eviction_holds_across_ten_thousand_inserts_with_hits_and_bypasses() {
    let mut cache = BoundedStrCache::<usize>::new();
    let mut model: VecDeque<(String, usize)> = VecDeque::with_capacity(MAX_STR_CACHE_ENTRIES);
    let mut expected_bytes = 0usize;
    let oversize = "w".repeat(MAX_STR_CACHE_BYTES + 1);
    let total = 10_000usize;

    for i in 0..total {
        let key = format!("label-{i:05}");
        assert_eq!(cache.with_or_insert(&key, |_| i, |&v| v), i);
        if model.len() == MAX_STR_CACHE_ENTRIES {
            let Some((evicted_key, _)) = model.pop_front() else {
                panic!("model must hold MAX_STR_CACHE_ENTRIES items");
            };
            expected_bytes -= evicted_key.len();
            assert!(!cache.contains(&evicted_key));
        }
        expected_bytes += key.len();
        model.push_back((key, i));

        // Hits must not refresh FIFO eviction order, and oversize keys must not evict.
        if i % 17 == 0 {
            if let Some((oldest_key, oldest_val)) = model.front() {
                assert_eq!(
                    cache.with_or_insert(oldest_key, |_| panic!("unexpected make on hit"), |&v| v),
                    *oldest_val
                );
            }
            assert_eq!(cache.with_or_insert(&oversize, |_| usize::MAX, |&v| v), usize::MAX);
            assert!(!cache.contains(&oversize));
        }
        assert_eq!(cache.len(), model.len());
        if i < 512 || i % 128 == 0 {
            assert_cache_invariants(&cache);
        }
    }

    assert_eq!((cache.len(), cache.total_key_bytes()), (MAX_STR_CACHE_ENTRIES, expected_bytes));
    assert_cache_invariants(&cache);
    for (key, val) in &model {
        assert!(cache.contains(key));
        assert_eq!(cache.with_or_insert(key, |_| panic!("resident key missed"), |&v| v), *val);
    }
    for i in 0..(total - MAX_STR_CACHE_ENTRIES) {
        assert!(!cache.contains(&format!("label-{i:05}")));
    }
}

#[test]
fn overwriting_full_64_byte_slots_with_shorter_keys_updates_bytes_and_ignores_tail() {
    let mut cache = BoundedStrCache::<usize>::new();
    let long_zero = "a".repeat(MAX_STR_CACHE_BYTES);
    assert_eq!(cache.with_or_insert(&long_zero, |_| 0usize, |&v| v), 0);
    let pad = "p".repeat(MAX_STR_CACHE_BYTES - 4);
    for i in 1..MAX_STR_CACHE_ENTRIES {
        let key = format!("{pad}{i:04}");
        assert_eq!(key.len(), MAX_STR_CACHE_BYTES);
        assert_eq!(cache.with_or_insert(&key, |_| i, |&v| v), i);
    }
    assert_eq!(cache.total_key_bytes(), STR_CACHE_SLAB_BYTES);

    // Overwrite slot 0 (`"aaa..."`, 64 B) with `"a"` (1 B) and remaining slots with 2 B keys.
    assert_eq!(cache.with_or_insert("a", |_| 1_000usize, |&v| v), 1_000);
    assert!(cache.contains("a") && !cache.contains(&long_zero) && !cache.contains("aa"));
    for i in 1..MAX_STR_CACHE_ENTRIES {
        assert_eq!(cache.with_or_insert(&format!("{i:02x}"), |_| 1_000 + i, |&v| v), 1_000 + i);
    }
    assert_eq!(cache.total_key_bytes(), 1 + (MAX_STR_CACHE_ENTRIES - 1) * 2);

    // Overwrite slot 0 again with empty string `""` (0 B).
    assert_eq!(cache.with_or_insert("", |_| 2_000usize, |&v| v), 2_000);
    assert!(cache.contains("") && !cache.contains("a"));
    assert_eq!(cache.total_key_bytes(), (MAX_STR_CACHE_ENTRIES - 1) * 2);
    assert_cache_invariants(&cache);
}

#[test]
fn wrap_around_backward_shift_deletion_and_full_collision_chain() {
    let mut storage = CacheStorage::<usize>::new();
    let s_a = storage.insert_with_hash(b"a", 254u64, 10);
    let s_b = storage.insert_with_hash(b"b", 254u64 + 256, 20);
    let s_c = storage.insert_with_hash(b"c", 0u64, 30);
    let s_d = storage.insert_with_hash(b"d", 255u64, 40);
    let s_e = storage.insert_with_hash(b"e", 1u64, 50);
    let s_f = storage.insert_with_hash(b"f", 254u64 + 512, 60);
    assert_eq!([s_a, s_b, s_c, s_d, s_e, s_f], [0, 1, 2, 3, 4, 5]);
    assert_storage_invariants(&storage);

    // Removing `a` at 254 pulls `b` into 254, keeps `c` at 0, and pulls `d, e, f` across 255 -> 0.
    storage.remove_bucket(s_a, 254u64);
    assert_eq!(
        [storage.buckets[254], storage.buckets[255], storage.buckets[0], storage.buckets[1], storage.buckets[2], storage.buckets[3]],
        [s_b as u8, s_d as u8, s_c as u8, s_e as u8, s_f as u8, STR_CACHE_EMPTY]
    );
    assert_eq!(storage.find_slot(b"a", 254u64), None);
    assert_eq!(storage.find_slot(b"b", 254u64 + 256), Some(s_b));
    assert_eq!(storage.find_slot(b"c", 0u64), Some(s_c));
    assert_eq!(storage.find_slot(b"d", 255u64), Some(s_d));
    assert_eq!(storage.find_slot(b"e", 1u64), Some(s_e));
    assert_eq!(storage.find_slot(b"f", 254u64 + 512), Some(s_f));

    // Removing `b` at 254 skips `d, c, e` (each already at its ideal) and pulls `f` across wrap.
    storage.remove_bucket(s_b, 254u64 + 256);
    assert_eq!(
        [storage.buckets[254], storage.buckets[255], storage.buckets[0], storage.buckets[1], storage.buckets[2]],
        [s_f as u8, s_d as u8, s_c as u8, s_e as u8, STR_CACHE_EMPTY]
    );
    assert_eq!(storage.find_slot(b"b", 254u64 + 256), None);
    assert_eq!(storage.find_slot(b"f", 254u64 + 512), Some(s_f));

    // Sustained full-capacity collision chain with identical 64-bit hashes anchored at bucket 255.
    let mut colliding = CacheStorage::<usize>::new();
    let fixed_hash = 0xDEAD_BEEF_CAFE_00FFu64;
    let total = MAX_STR_CACHE_ENTRIES + 512;
    for i in 0..total {
        let key = format!("col-{i:04}");
        let slot = colliding.insert_with_hash(key.as_bytes(), fixed_hash, i);
        assert_eq!(colliding.values[slot], i);
        assert_storage_invariants(&colliding);
    }
    assert_eq!(colliding.values.len(), MAX_STR_CACHE_ENTRIES);
    for i in (total - MAX_STR_CACHE_ENTRIES)..total {
        let key = format!("col-{i:04}");
        let Some(slot) = colliding.find_slot(key.as_bytes(), fixed_hash) else {
            panic!("missing resident colliding key {key}");
        };
        assert_eq!(colliding.values[slot], i);
    }
    assert_eq!(colliding.find_slot(b"col-0000", fixed_hash), None);
}

#[test]
fn drops_evicted_transient_and_remaining_values_in_fifo_order() {
    let drops = Rc::new(RefCell::new(Vec::<usize>::new()));
    let mut cache = BoundedStrCache::<TrackDrop>::new();

    for i in 0..MAX_STR_CACHE_ENTRIES {
        let log = Rc::clone(&drops);
        assert_eq!(cache.with_or_insert(&format!("d-{i:03}"), |_| TrackDrop { id: i, log }, |v| v.id), i);
    }
    assert!(drops.borrow().is_empty());

    let oversize = "t".repeat(MAX_STR_CACHE_BYTES + 1);
    let log = Rc::clone(&drops);
    assert_eq!(cache.with_or_insert(&oversize, |_| TrackDrop { id: 9_999, log }, |v| v.id), 9_999);
    assert_eq!(drops.borrow().as_slice(), [9_999usize].as_slice());
    assert_eq!(cache.with_or_insert("d-000", |_| panic!("unexpected make on hit"), |v| v.id), 0);
    assert_eq!(drops.borrow().as_slice(), [9_999usize].as_slice());

    for i in MAX_STR_CACHE_ENTRIES..(MAX_STR_CACHE_ENTRIES * 2) {
        let log = Rc::clone(&drops);
        assert_eq!(cache.with_or_insert(&format!("d-{i:03}"), |_| TrackDrop { id: i, log }, |v| v.id), i);
    }
    let expected: Vec<usize> = core::iter::once(9_999).chain(0..MAX_STR_CACHE_ENTRIES).collect();
    assert_eq!(drops.borrow().as_slice(), expected.as_slice());

    drop(cache);
    assert_eq!(drops.borrow().len(), 1 + MAX_STR_CACHE_ENTRIES * 2);
}

#[cfg(panic = "unwind")]
#[test]
fn make_panic_leaves_cache_unallocated_or_consistent() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let mut cache = BoundedStrCache::<usize>::new();
    let empty_res = catch_unwind(AssertUnwindSafe(|| {
        cache.with_or_insert("boom-empty", |_| panic!("make failed"), |&v| v)
    }));
    assert!(empty_res.is_err());
    assert!(cache.storage.is_none());
    assert_eq!((cache.len(), cache.total_key_bytes()), (0, 0));

    for i in 0..MAX_STR_CACHE_ENTRIES {
        assert_eq!(cache.with_or_insert(&format!("p-{i:03}"), |_| i, |&v| v), i);
    }
    assert_cache_invariants(&cache);

    let full_res = catch_unwind(AssertUnwindSafe(|| {
        cache.with_or_insert("boom-full", |_| panic!("make failed"), |&v| v)
    }));
    assert!(full_res.is_err());
    assert_eq!(cache.len(), MAX_STR_CACHE_ENTRIES);
    assert!(cache.contains("p-000") && !cache.contains("boom-full"));
    assert_cache_invariants(&cache);
}
