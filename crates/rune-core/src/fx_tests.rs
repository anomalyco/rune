use std::hash::{BuildHasher, Hash, Hasher};

use super::{FxBuildHasher, FxHashMap, FxHashSet, FxHasher};

#[test]
fn fx_build_hasher_matches_reference_vectors() {
    let b32 = cfg!(target_pointer_width = "32");
    assert_eq!(FxBuildHasher.hash_one(0_u64), 0);
    assert_eq!(
        FxBuildHasher.hash_one(1_u64),
        if b32 {
            275_023_839
        } else {
            12_157_901_119_326_311_915
        }
    );
    assert_eq!(
        FxBuildHasher.hash_one(100_u32),
        if b32 {
            3_844_759_569
        } else {
            16_751_747_135_202_103_309
        }
    );
    assert_eq!(
        FxBuildHasher.hash_one(1_u128),
        if b32 {
            1_860_738_631
        } else {
            13_032_756_267_696_824_044
        }
    );
}

#[test]
fn fx_hasher_handles_all_byte_slice_lengths_and_seeds() {
    let mut prev = FxBuildHasher.hash_one(b"".as_slice());
    for len in 1..=64 {
        let buf: Vec<u8> = (0..len).map(|i| (i * 31 + 7) as u8).collect();
        let h = FxBuildHasher.hash_one(&buf[..]);
        assert_ne!(h, prev, "length {len} collided with previous length");
        prev = h;
    }

    let mut a = FxHasher::with_seed(1);
    let mut b = FxHasher::with_seed(2);
    42_u64.hash(&mut a);
    42_u64.hash(&mut b);
    assert_ne!(a.finish(), b.finish());
}

#[test]
fn fx_map_and_set_round_trip() {
    let mut map: FxHashMap<&str, usize> = FxHashMap::default();
    map.insert("alpha", 1);
    map.insert("beta", 2);
    assert_eq!(map.get("alpha"), Some(&1));
    assert_eq!(map.get("beta"), Some(&2));

    let mut set: FxHashSet<u32> = FxHashSet::default();
    assert!(set.insert(7));
    assert!(!set.insert(7));
    assert!(set.contains(&7));
}
