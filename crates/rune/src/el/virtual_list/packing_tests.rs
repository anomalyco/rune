//! Unit tests for `VirtualList` packed storage: 24-byte SSO [`RowKey`], 4-byte NaN-boxed
//! [`OptExtent`], compact `(u32, u32)` [`Places`] tables, and exact `estimated_bytes()` accounting.

use std::borrow::{Borrow, Cow};
use std::hash::BuildHasher;

use super::row_key::INLINE_CAP;
use super::*;

#[test]
fn packed_virtual_list_type_sizes() {
    assert!(size_of::<RowKey>() <= 24, "RowKey must stay <= 24 bytes, got {}", size_of::<RowKey>());
    assert_eq!(size_of::<OptExtent>(), 4, "OptExtent must pack into 4 bytes");
    assert!(size_of::<heights::StampSlot>() <= 16, "StampSlot must box KnownHeightsStamp (<= 16 B)");
    assert_eq!(size_of::<(u32, u32)>() + 1, 9, "Places::by_hash bucket + ctrl byte must be 9 bytes");
}

#[test]
fn row_key_inline_and_spilled_utf8_round_trips_and_allocations() {
    let hasher = rune_core::fx::FxBuildHasher;

    // 0..=22 byte ASCII keys stay inline with zero heap allocations.
    for len in 0..=INLINE_CAP {
        let s: String = (0..len).map(|i| (b'a' + (i % 26) as u8) as char).collect();
        let before = crate::tooling::test_alloc::allocs();
        let from_ref = RowKey::from(s.as_str());
        let from_cow = RowKey::from(Cow::Borrowed(s.as_str()));
        let cloned = from_ref.clone();
        assert_eq!(
            crate::tooling::test_alloc::allocs() - before,
            0,
            "inline RowKey (len {len}) must allocate zero heap bytes"
        );
        assert!(from_ref.is_inline());
        assert_eq!(from_ref.heap_bytes(), 0);
        assert_eq!(from_ref.as_str(), s.as_str());
        assert_eq!(&*from_ref, s.as_str());
        assert_eq!(from_ref.as_ref(), s.as_str());
        assert_eq!(Borrow::<str>::borrow(&from_ref), s.as_str());
        assert_eq!(from_ref, from_cow);
        assert_eq!(from_ref, cloned);
        assert_eq!(from_ref, s.as_str());
        assert_eq!(from_ref, s);
        assert_eq!(s, from_ref);
        assert_eq!(Cow::Borrowed(s.as_str()), from_ref);
        assert_eq!(hasher.hash_one(&from_ref), hasher.hash_one(s.as_str()));

        let from_owned = RowKey::from(s.clone());
        assert!(from_owned.is_inline());
        assert_eq!(from_owned.heap_bytes(), 0);
        assert_eq!(from_owned.into_string(), s);
    }

    // Multi-byte UTF-8 inline boundary (<= 22 B) and spilled (> 22 B) round-trips.
    let utf8_inline = [
        "",
        "é",                       // 2 B
        "日本語",                  // 9 B
        "🦀🦀🦀🦀🦀",              // 20 B
        "🦀🦀🦀🦀🦀ab",            // 22 B exact cap
        "café-row-π-1234",         // 17 B
    ];
    for sample in utf8_inline {
        assert!(sample.len() <= INLINE_CAP);
        let key = RowKey::from(sample);
        assert!(key.is_inline(), "{sample:?} must stay inline");
        assert_eq!(key.heap_bytes(), 0);
        assert_eq!(key.as_str(), sample);
        assert_eq!(hasher.hash_one(&key), hasher.hash_one(sample));
        assert_eq!(key.into_string(), sample);
    }

    let spilled_samples = [
        "01234567890123456789012", // 23 B (INLINE_CAP + 1)
        "diff-hunk/src/runtime/commit/measure/virtuals.rs:420",
        "🦀🦀🦀🦀🦀🦀",            // 24 B multi-byte UTF-8
        "日本語の仮想リストキー・テスト",
    ];
    for sample in spilled_samples {
        assert!(sample.len() > INLINE_CAP);
        let from_ref = RowKey::from(sample);
        let from_str = RowKey::from(sample.to_owned());
        let from_cow = RowKey::from(Cow::Owned(sample.to_owned()));
        let rc_hdr = 2 * size_of::<usize>();
        assert!(!from_ref.is_inline(), "{sample:?} must spill");
        assert!(!from_str.is_inline());
        assert_eq!(from_ref.heap_bytes(), rc_hdr + sample.len());
        assert_eq!(from_str.heap_bytes(), rc_hdr + sample.len());
        assert_eq!(from_ref, from_str);
        assert_eq!(from_ref, from_cow);
        assert_eq!(from_ref.as_str(), sample);
        let clone_before = crate::tooling::test_alloc::allocs();
        let cloned = from_ref.clone();
        assert_eq!(
            crate::tooling::test_alloc::allocs() - clone_before,
            0,
            "spilled RowKey::clone must bump Rc<str> refcount with zero heap allocations"
        );
        assert_eq!(cloned.as_ptr(), from_ref.as_ptr());
        assert_eq!(cloned.as_str(), sample);
        assert_eq!(hasher.hash_one(&from_ref), hasher.hash_one(sample));
        assert_eq!(from_str.into_string(), sample);
    }
}

#[test]
fn row_key_in_place_dup_dedup_covers_inline_spill_boundary_and_spilled_keys() {
    let boundary_inline = "0123456789012345678"; // 19 B -> + "#dup1" = 24 B (spills!)
    let long_key = "very-long-virtual-list-row-key-spilled"; // 38 B
    let mut keys: Vec<RowKey> = vec![
        RowKey::from("r1"),
        RowKey::from("r1"),
        RowKey::from(boundary_inline),
        RowKey::from(boundary_inline),
        RowKey::from(long_key),
        RowKey::from(long_key),
    ];

    let (places, renamed) = Places::from_keys_deduping(&mut keys);
    assert_eq!(
        renamed,
        vec![
            (1, "r1".to_owned()),
            (3, boundary_inline.to_owned()),
            (5, long_key.to_owned()),
        ]
    );
    assert_eq!(
        keys,
        [
            "r1",
            "r1#dup1",
            boundary_inline,
            "0123456789012345678#dup1",
            long_key,
            "very-long-virtual-list-row-key-spilled#dup1",
        ]
    );
    assert!(keys[0].is_inline());
    assert!(keys[1].is_inline());
    assert!(keys[2].is_inline());
    assert!(!keys[3].is_inline(), "renamed boundary key exceeding 22 B must spill");
    assert!(!keys[4].is_inline());
    assert!(!keys[5].is_inline());

    for (i, key) in keys.iter().enumerate() {
        assert_eq!(places.get(&keys, key), Some(i));
    }
    let exact_spilled: usize = keys.iter().map(RowKey::heap_bytes).sum();
    assert_eq!(places.keys_heap_bytes(), exact_spilled);
}

#[test]
fn places_forced_32bit_hash_collisions_route_losslessly_through_collided() {
    let long_a = "spilled-colliding-key-alpha-000001";
    let long_b = "spilled-colliding-key-beta-000002";
    let mut keys: Vec<RowKey> = vec![
        RowKey::from("inline-a"),
        RowKey::from("inline-b"),
        RowKey::from(long_a),
        RowKey::from(long_b),
        RowKey::from("inline-b"),
        RowKey::from(long_a),
        RowKey::from("bucket-two-a"),
        RowKey::from("bucket-two-b"),
    ];

    // Force keys into just two 32-bit hash buckets so both inline and spilled keys collide.
    let hash_fn = |k: &str| -> u32 {
        if k.starts_with("bucket-two") {
            0x0000_0002
        } else {
            0xDEAD_BEEF
        }
    };

    let (places, renamed) = Places::from_keys_deduping_with(&mut keys, hash_fn);
    assert_eq!(
        renamed,
        vec![(4, "inline-b".to_owned()), (5, long_a.to_owned())]
    );
    assert_eq!(keys[4], "inline-b#dup1");
    assert_eq!(keys[5], "spilled-colliding-key-alpha-000001#dup1");
    assert_eq!(
        places.collided_len(),
        6,
        "2 buckets hold 2 primary keys in by_hash; remaining 6 unique keys route to collided"
    );

    for (i, key) in keys.iter().enumerate() {
        assert_eq!(
            places.get_hashed(&keys, key, hash_fn(key)),
            Some(i),
            "collided key {key:?} must resolve to index {i}"
        );
    }
    assert_eq!(places.get_hashed(&keys, "absent", 0xDEAD_BEEF), None);
    assert_eq!(places.get_hashed(&keys, "absent", 0x0000_0002), None);
    assert_eq!(places.get_hashed(&keys, "inline-a", 0x1234_5678), None);

    let expected_keys_heap: usize = keys.iter().map(RowKey::heap_bytes).sum();
    assert_eq!(places.keys_heap_bytes(), expected_keys_heap);
    // Primary keys ("inline-a" and "bucket-two-a") live only in by_hash; the 3 spilled keys live in collided.
    let expected_collided_heap = keys[2].heap_bytes() + keys[3].heap_bytes() + keys[5].heap_bytes();
    assert_eq!(places.collided_heap_bytes(), expected_collided_heap);
    let expected_places_bytes = places.by_hash_capacity() * (size_of::<(u32, u32)>() + 1)
        + places.collided_capacity() * (size_of::<(RowKey, u32)>() + 1)
        + expected_collided_heap;
    assert_eq!(places.estimated_bytes(), expected_places_bytes);
}

#[test]
fn opt_extent_handles_none_zero_finite_and_non_finite_values() {
    assert!(OptExtent::NONE.is_none());
    assert!(!OptExtent::NONE.is_some());
    assert_eq!(OptExtent::NONE.to_option(), None);
    assert_eq!(OptExtent::NONE, OptExtent::NONE);
    assert_eq!(OptExtent::default(), OptExtent::NONE);
    assert_eq!(OptExtent::from_option(None), OptExtent::NONE);

    let zero = OptExtent::from_option(Some(0.0));
    assert!(zero.is_some());
    assert!(!zero.is_none());
    assert_eq!(zero.to_option(), Some(0.0));
    assert_ne!(zero, OptExtent::NONE);

    let finite = OptExtent::from_option(Some(42.5));
    assert!(finite.is_some());
    assert_eq!(finite.to_option(), Some(42.5));
    assert_eq!(Option::<f32>::from(finite), Some(42.5));

    // Non-finite inputs (NaN, +/-Inf) map cleanly to NONE without panicking.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let packed = OptExtent::from_option(Some(bad));
        assert!(packed.is_none(), "non-finite {bad:?} must map to OptExtent::NONE");
        assert_eq!(packed.to_option(), None);
        assert_eq!(packed, OptExtent::NONE);
    }

    // VirtualList slot counters stay exact when storing None, 0.0, 42.5, and NaN.
    let mut v = VirtualList::default();
    v.set_estimate(20.0);
    v.set_keys_deduping(vec!["a".into(), "b".into(), "c".into()], 1, None, false);
    assert_eq!(v.set_measured_slot(0, Some(0.0)), None);
    assert_eq!(v.set_measured_slot(1, Some(42.5)), None);
    assert_eq!(v.set_measured_slot(2, Some(f32::NAN)), None);
    assert_eq!(v.measured_height(0), Some(0.0));
    assert_eq!(v.measured_height(1), Some(42.5));
    assert_eq!(v.measured_height(2), None);
    assert_eq!(v.heights_cache.measured_count, 2);
    assert_eq!(v.set_measured_slot(1, Some(f32::NAN)), Some(42.5));
    assert_eq!(v.measured_height(1), None);
    assert_eq!(v.heights_cache.measured_count, 1);
}

#[test]
fn non_finite_set_height_and_set_row_height_keep_measured_and_extents_in_sync() {
    let mut v = VirtualList::default();
    v.set_estimate(20.0);
    v.set_keys_deduping(vec!["a".into(), "b".into(), "c".into()], 1, None, false);
    v.set_known_heights(false, |i| (i == 1).then_some(48.0));
    v.set_row_estimates(false, |i| (i == 2).then_some(36.0));

    v.set_height("a", 50.0);
    v.set_row_height(1, 70.0);
    v.set_height("c", 90.0);
    assert_eq!(v.heights_cache.measured_count, 3);
    assert_eq!(v.prefix(3), 50.0 + 70.0 + 90.0);

    // Non-finite inputs clear measured and fall back to default / known / per-row estimate
    // rather than storing 0.0 in extents while measured holds NONE.
    v.set_height("a", f32::NAN);
    v.set_row_height(1, f32::INFINITY);
    v.set_height("c", f32::NEG_INFINITY);
    assert_eq!(v.measured_height(0), None);
    assert_eq!(v.measured_height(1), None);
    assert_eq!(v.measured_height(2), None);
    assert_eq!(v.heights_cache.measured_count, 0);
    assert_eq!(v.height("a"), 20.0);
    assert_eq!(v.height("b"), 48.0);
    assert_eq!(v.height("c"), 36.0);
    assert_eq!(v.prefix(3), 20.0 + 48.0 + 36.0);
}

#[test]
fn virtual_list_estimated_bytes_accounts_exactly_for_inline_spilled_opt_extent_and_places() {
    let mut v = VirtualList { viewport: 400.0, ..Default::default() };
    v.set_estimate(24.0);

    // 1. All inline keys (0 spilled heap bytes) + measured (4 B/row) + compact by_hash (9 B/bucket).
    let inline_keys: Vec<RowKey> = (0..128).map(|i| RowKey::from(format!("row-{i}"))).collect();
    assert!(inline_keys.iter().all(RowKey::is_inline));
    v.set_keys_deduping(inline_keys, 1, None, false);
    assert_eq!(v.places.keys_heap_bytes(), 0);

    let expected_inline = v.keys.capacity() * size_of::<RowKey>()
        + v.places.estimated_bytes()
        + v.measured.capacity() * size_of::<OptExtent>()
        + v.born.capacity() * size_of::<u64>()
        + v.extents.estimated_bytes();
    assert_eq!(v.estimated_bytes(), expected_inline);

    // 2. Populating known + estimates adds 4 B * capacity each, and spilled keys add exact Box<str> bytes.
    let mixed_keys: Vec<RowKey> = (0..128)
        .map(|i| {
            if i % 2 == 0 {
                RowKey::from(format!("short-{i}"))
            } else {
                RowKey::from(format!("spilled-virtual-row-key-number-{i:04}"))
            }
        })
        .collect();
    let expected_spilled: usize = mixed_keys.iter().map(RowKey::heap_bytes).sum();
    assert!(expected_spilled > 0);
    v.set_keys_deduping(mixed_keys, 2, None, false);
    assert_eq!(v.places.keys_heap_bytes(), expected_spilled);
    v.set_known_heights(false, |i| (i % 4 == 0).then_some(48.0));
    v.set_row_estimates(false, |i| (i % 4 == 1).then_some(36.0));

    let expected_mixed = v.keys.capacity() * size_of::<RowKey>()
        + expected_spilled
        + v.places.estimated_bytes()
        + v.measured.capacity() * size_of::<OptExtent>()
        + v.known.capacity() * size_of::<OptExtent>()
        + v.estimates.capacity() * size_of::<OptExtent>()
        + v.born.capacity() * size_of::<u64>()
        + v.extents.estimated_bytes();
    assert_eq!(v.estimated_bytes(), expected_mixed);

    // 3. Appending both inline and spilled keys keeps keys_heap_bytes and estimated_bytes exact.
    let extra_spilled = "appended-spilled-virtual-row-key-extra";
    assert!(
        v.append_row_keys(
            vec![RowKey::from("app-inline"), RowKey::from(extra_spilled)],
            3,
            None,
        )
        .is_some()
    );
    let extra_spilled_bytes = 2 * size_of::<usize>() + extra_spilled.len();
    assert_eq!(v.places.keys_heap_bytes(), expected_spilled + extra_spilled_bytes);
    let expected_after_append = v.keys.capacity() * size_of::<RowKey>()
        + expected_spilled
        + extra_spilled_bytes
        + v.places.estimated_bytes()
        + v.measured.capacity() * size_of::<OptExtent>()
        + v.known.capacity() * size_of::<OptExtent>()
        + v.estimates.capacity() * size_of::<OptExtent>()
        + v.born.capacity() * size_of::<u64>()
        + v.extents.estimated_bytes();
    assert_eq!(v.estimated_bytes(), expected_after_append);

    // 4. Shared spilled Rc<str> keys cloned into anchor/focused/selected/reveal must not double-count.
    let shared_spilled = v.keys.back().unwrap().clone();
    assert!(!shared_spilled.is_inline());
    v.anchor = Some((shared_spilled.clone(), 0.0));
    v.focused_row = Some(shared_spilled.clone());
    v.selected_row = Some(shared_spilled.clone());
    v.reveal_selected = Some(shared_spilled);
    assert_eq!(
        v.estimated_bytes(),
        expected_after_append,
        "spilled RowKeys shared with self.keys must not double-count in estimated_bytes"
    );

    // Non-keys spilled Rc<str> shared between selected_row and reveal_selected counts once.
    let orphan = RowKey::from("orphan-spilled-virtual-row-key-outside-keys");
    v.selected_row = Some(orphan.clone());
    v.reveal_selected = Some(orphan.clone());
    assert_eq!(
        v.estimated_bytes(),
        expected_after_append + orphan.heap_bytes(),
        "orphan spilled RowKey shared across fields must count once"
    );
}

#[test]
fn row_key_eq_str_exhaustive_lengths_utf8_and_single_byte_diffs() {
    use std::borrow::Cow;

    // Cover every length 0..=40 (0..=3 direct bytes, 4..=7 u32 chunks, 8..=16 u64 chunks,
    // 17..=22 inline slice eq, 23..=40 spilled Box<str> slice eq).
    let base = "abcdefghijklmnopqrstuvwxyz0123456789ABCD";
    assert_eq!(base.len(), 40);
    for len in 0..=40 {
        let s = &base[..len];
        let rk = RowKey::new(s);
        assert_eq!(rk.is_inline(), len <= INLINE_CAP);
        assert!(rk.eq_str(s), "exact match failed at len={len}");
        assert!(rk == *s);
        assert_eq!(rk, s);
        assert_eq!(rk, s.to_owned());
        assert_eq!(rk, Cow::Borrowed(s));
        assert_eq!(rk, Cow::Owned(s.to_owned()));
        assert!(*s == rk);
        assert_eq!(s, rk);
        assert_eq!(s.to_owned(), rk);
        assert_eq!(Cow::Borrowed(s), rk);
        assert_eq!(Cow::Owned(s.to_owned()), rk);
        assert_eq!(rk, RowKey::new(s));

        // Length +- 1 mismatches.
        let longer = format!("{s}!");
        assert!(!rk.eq_str(&longer), "longer mismatch failed at len={len}");
        if len > 0 {
            assert!(!rk.eq_str(&s[..len - 1]), "shorter mismatch failed at len={len}");
            // Single-byte diff at start, middle, and end positions.
            for pos in [0, len / 2, len - 1] {
                let mut mutated = s.as_bytes().to_vec();
                mutated[pos] ^= 0x01;
                let diff = std::str::from_utf8(&mutated).unwrap();
                assert!(
                    !rk.eq_str(diff),
                    "single-byte diff at len={len} pos={pos} must not match"
                );
                assert_ne!(rk, RowKey::new(diff));
            }
        }
    }

    // Multi-byte UTF-8 keys spanning 2-, 3-, and 4-byte code points across all chunk sizes.
    let utf8_samples = [
        "é",
        "€€",
        "🦀",
        "row-é-1",
        "row-🦀-42",
        "αβγδεζηθ",
        "prefix-🦀-suffix",
        "long-utf8-key-🦀-exceeding-inline-cap-22",
    ];
    for &sample in &utf8_samples {
        let rk = RowKey::new(sample);
        assert!(rk.eq_str(sample), "utf8 exact match failed for {sample:?}");
        let mut alt = sample.to_owned();
        alt.pop();
        alt.push('Z');
        assert!(!rk.eq_str(&alt), "utf8 diff match failed for {sample:?}");
    }
}

#[test]
fn set_row_height_o1_unchanged_short_circuit_and_invalidation() {
    let mut v = VirtualList::default();
    let keys: Vec<RowKey> = (0..64).map(|i| RowKey::from(format!("r-{i}"))).collect();
    v.set_keys_deduping(keys, 1, None, false);

    // First measurement sets slot and bumps extents_gen.
    let gen0 = v.extents.extents_gen();
    v.set_row_height(10, 34.0);
    let gen1 = v.extents.extents_gen();
    assert!(gen1 > gen0, "initial set_row_height must update RowExtentIndex");
    assert_eq!(v.measured_height(10), Some(34.0));

    // Bit-exact repeat while clean & non-stale must short-circuit in O(1) without bumping gen.
    v.set_row_height(10, 34.0);
    assert_eq!(
        v.extents.extents_gen(),
        gen1,
        "unchanged bit-exact set_row_height must not descend RowExtentIndex or bump mutation_gen"
    );

    // Distinct value updates extent and bumps gen.
    v.set_row_height(10, 48.0);
    let gen2 = v.extents.extents_gen();
    assert!(gen2 > gen1);
    assert_eq!(v.measured_height(10), Some(48.0));

    // +0.0 vs -0.0 have different bit patterns so bit-exact check must not conflate them.
    v.set_row_height(11, 0.0);
    let gen3 = v.extents.extents_gen();
    v.set_row_height(11, 0.0);
    assert_eq!(v.extents.extents_gen(), gen3);
    v.set_row_height(11, -0.0);
    assert_eq!(v.measured_height(11).unwrap().to_bits(), (-0.0f32).to_bits());

    // When RowExtentIndex has stale runs, set_row_height must NOT skip refreshing the row's gen.
    v.extents.invalidate_generation();
    assert!(v.extents.has_stale());
    let gen_stale = v.extents.extents_gen();
    v.set_row_height(10, 48.0);
    assert!(
        v.extents.extents_gen() > gen_stale,
        "stale RowExtentIndex must bypass unchanged short-circuit"
    );

    // Non-finite input must fall through to sync_row_extent and clear the measured slot.
    v.set_row_height(10, f32::NAN);
    assert_eq!(v.measured_height(10), None);
}