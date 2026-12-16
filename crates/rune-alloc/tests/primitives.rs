use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hash, Hasher};
use std::mem::size_of;
use std::rc::Rc;

use rune_alloc::{
    Entry, FlatMap, FlatSet, FxBuildHasher, FxHasher, SmallBuf, SmallVec, bitflags, hash_bytes,
    hash_bytes_with_seed, hash_one, memchr, memchr2, memchr3, memmem, memrchr, memrchr2, memrchr3,
    rmemmem,
};

#[derive(Clone, Copy)]
struct ConstBuildHasher(u64);

struct ConstHasher(u64);

impl Hasher for ConstHasher {
    fn write(&mut self, _bytes: &[u8]) {}
    fn finish(&self) -> u64 {
        self.0
    }
}

impl BuildHasher for ConstBuildHasher {
    type Hasher = ConstHasher;
    fn build_hasher(&self) -> ConstHasher {
        ConstHasher(self.0)
    }
}

#[derive(Clone, Copy)]
struct LowBitsBuildHasher;

struct LowBitsHasher(u64);

impl Hasher for LowBitsHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.wrapping_add(u64::from(b));
        }
    }
    fn write_u32(&mut self, i: u32) {
        self.0 = u64::from(i % 8);
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

impl BuildHasher for LowBitsBuildHasher {
    type Hasher = LowBitsHasher;
    fn build_hasher(&self) -> LowBitsHasher {
        LowBitsHasher(0)
    }
}

/// Non-Copy, non-Default item that counts drops.
#[derive(Debug)]
struct Tracked {
    id: u32,
    drops: Rc<Cell<usize>>,
}

impl Tracked {
    fn new(id: u32, drops: &Rc<Cell<usize>>) -> Self {
        Self {
            id,
            drops: Rc::clone(drops),
        }
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

impl PartialEq for Tracked {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for Tracked {}

impl Hash for Tracked {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

#[derive(Debug, Clone)]
struct KeyById {
    id: u32,
    tag: &'static str,
}

impl PartialEq for KeyById {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for KeyById {}

impl Hash for KeyById {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

#[test]
fn small_vec_inline_spill_and_slice_ops() {
    let mut sv: SmallVec<i32, 4> = SmallVec::new();
    assert!(sv.is_empty());
    assert_eq!(sv.len(), 0);
    assert_eq!(sv.capacity(), 4);
    assert_eq!(SmallVec::<i32, 4>::inline_capacity(), 4);
    assert!(!sv.spilled());
    assert_eq!(sv.pop(), None);

    sv.extend_from_slice(&[]);
    assert!(!sv.spilled());

    for i in 1..=4 {
        sv.push(i);
    }
    assert!(!sv.spilled());
    assert_eq!(sv.as_slice(), &[1, 2, 3, 4]);
    assert_eq!(&*sv, &[1, 2, 3, 4]);
    sv[1] = 20;
    sv.as_mut_slice()[3] = 40;
    assert_eq!(sv, [1, 20, 3, 40]);

    // 5th element spills to the heap.
    sv.push(5);
    assert!(sv.spilled());
    assert!(sv.capacity() >= 5);
    assert_eq!(sv, [1, 20, 3, 40, 5]);
    assert_eq!(sv.pop(), Some(5));
    assert!(sv.spilled());

    sv.truncate(2);
    assert_eq!(sv, [1, 20]);
    sv.truncate(99);
    assert_eq!(sv, [1, 20]);
    sv.clear();
    assert!(sv.is_empty());
    assert!(sv.spilled());
}

#[test]
fn small_vec_zero_inline_insert_remove_retain_and_iter() {
    let mut z: SmallVec<u16, 0> = SmallVec::default();
    assert!(!z.spilled());
    z.push(7);
    assert!(z.spilled());
    assert_eq!(z, [7]);

    let mut sv: SmallVec<u32, 4> = SmallVec::from(&[10, 30][..]);
    assert!(!sv.spilled());
    sv.insert(1, 20);
    sv.insert(0, 5);
    assert!(!sv.spilled());
    assert_eq!(sv, [5, 10, 20, 30]);
    sv.insert(2, 15);
    assert!(sv.spilled());
    assert_eq!(sv, [5, 10, 15, 20, 30]);
    assert_eq!(sv.remove(1), 10);
    assert_eq!(sv.swap_remove(0), 5);
    assert_eq!(sv, [30, 15, 20]);
    sv.retain(|&x| x >= 20);
    assert_eq!(sv, [30, 20]);

    // Inline retain_mut, remove, swap_remove, and double-ended IntoIter.
    let mut inline: SmallVec<u32, 4> = SmallVec::from([1, 2, 3, 4]);
    assert_eq!(inline.remove(0), 1);
    assert_eq!(inline.swap_remove(0), 2);
    assert_eq!(inline, [4, 3]);
    inline.extend_from_slice(&[5, 6]);
    assert!(!inline.spilled());
    inline.retain_mut(|x| {
        *x *= 2;
        *x > 6
    });
    assert_eq!(inline, [8, 10, 12]);
    let mut it = inline.clone().into_iter();
    assert_eq!(it.len(), 3);
    assert_eq!(it.next(), Some(8));
    assert_eq!(it.next_back(), Some(12));
    assert_eq!(it.next(), Some(10));
    assert_eq!(it.next(), None);
    assert_eq!(inline.into_vec(), vec![8, 10, 12]);

    // Fallible reserve and ZST overflow.
    let mut r: SmallVec<u8, 4> = SmallVec::with_capacity(2);
    assert!(!r.spilled());
    assert!(r.try_reserve(4).is_ok());
    assert!(!r.spilled());
    assert!(r.try_reserve(usize::MAX).is_err());
    assert!(!r.spilled());

    let mut zst: SmallVec<(), 2> = SmallVec::new();
    zst.push(());
    assert!(zst.try_reserve(usize::MAX).is_err());
}

#[test]
fn small_buf_non_copy_drops_and_operations() {
    const EMPTY: SmallBuf<String, 3> = SmallBuf::new();
    assert!(EMPTY.is_empty());
    assert_eq!(SmallBuf::<String, 3>::inline_capacity(), 3);

    let drops = Rc::new(Cell::new(0));
    {
        let mut buf: SmallBuf<Tracked, 4> = SmallBuf::new();
        for id in 0..4 {
            buf.push(Tracked::new(id, &drops));
        }
        assert!(!buf.spilled());
        assert_eq!(buf.first().map(|t| t.id), Some(0));
        assert_eq!(buf.last().map(|t| t.id), Some(3));
        assert_eq!(buf[2].id, 2);
        buf[2].id = 20;
        assert_eq!(buf.get(2).map(|t| t.id), Some(20));
        assert_eq!(buf.get(4), None);

        assert_eq!(buf.remove(1).id, 1);
        assert_eq!(drops.get(), 1);
        assert_eq!(buf.swap_remove(0).id, 0);
        assert_eq!(drops.get(), 2);
        assert_eq!(buf.len(), 2);

        buf.push(Tracked::new(30, &drops));
        buf.push(Tracked::new(40, &drops));
        assert!(!buf.spilled());
        buf.retain(|t| t.id >= 20);
        assert_eq!(drops.get(), 3);
        assert_eq!(buf.len(), 3);

        buf.truncate(2);
        assert_eq!(drops.get(), 4);
        assert_eq!(buf.pop().map(|t| t.id), Some(30));
        assert_eq!(drops.get(), 5);

        // Spill with non-Copy elements.
        for id in 100..105 {
            buf.push(Tracked::new(id, &drops));
        }
        assert!(buf.spilled());
        assert_eq!(buf.len(), 6);
        assert_eq!(drops.get(), 5);

        // Partial IntoIter drop must drop remaining elements cleanly.
        let mut iter = buf.into_iter();
        assert_eq!(iter.next().map(|t| t.id), Some(20));
        assert_eq!(iter.next_back().map(|t| t.id), Some(104));
        assert_eq!(iter.len(), 4);
        drop(iter);
    }
    assert_eq!(drops.get(), 11);

    // Inline partial IntoIter drop and make_slice / extend_from_slice.
    let mut sbuf: SmallBuf<String, 3> = SmallBuf::new();
    assert_eq!(sbuf.make_slice(), &[] as &[String]);
    assert_eq!(sbuf.make_mut_slice(), &mut [] as &mut [String]);
    assert!(!sbuf.spilled());
    sbuf.extend_from_slice(&[String::from("a"), String::from("b")]);
    assert!(!sbuf.spilled());
    assert!(sbuf.try_reserve(usize::MAX).is_err());
    assert!(!sbuf.spilled());
    let cloned = sbuf.clone();
    assert_eq!(sbuf, cloned);
    assert_eq!(hash_one(&sbuf), hash_one(&cloned));
    assert_eq!(format!("{sbuf:?}"), "[\"a\", \"b\"]");
    sbuf.extend_from_slice(&[String::from("c"), String::from("d")]);
    assert!(sbuf.spilled());
    assert_eq!(sbuf.make_slice(), &["a", "b", "c", "d"]);
    sbuf.clear();
    assert!(sbuf.is_empty());
}

#[test]
fn fx_hasher_lengths_seeds_and_sizes() {
    assert_eq!(size_of::<FxBuildHasher>(), 0);
    assert_eq!(
        size_of::<FlatMap<u64, u64>>(),
        size_of::<Vec<u8>>() + size_of::<usize>()
    );

    let mut seen = HashSet::new();
    for len in 0..=64 {
        let data: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(7)).collect();
        let h0 = hash_bytes(&data);
        let h0_again = hash_bytes_with_seed(&data, 0);
        let h1 = hash_bytes_with_seed(&data, 1);
        assert_eq!(h0, h0_again);
        assert_ne!(h0, h1);
        assert!(seen.insert(h0));
    }

    let mut a = FxHasher::new();
    a.write_u8(1);
    a.write_u16(2);
    a.write_u32(3);
    a.write_u64(4);
    a.write_u128(5);
    a.write_usize(6);
    a.write(b"rune-alloc");

    let mut b = FxBuildHasher.build_hasher();
    b.write_u8(1);
    b.write_u16(2);
    b.write_u32(3);
    b.write_u64(4);
    b.write_u128(5);
    b.write_usize(6);
    b.write(b"rune-alloc");
    assert_eq!(a.finish(), b.finish());

    let c = FxHasher::with_seed(42);
    assert_ne!(FxHasher::default().finish(), c.finish());
}

#[test]
fn flat_map_basic_growth_no_tombstones_and_borrowed_lookup() {
    let mut map: FlatMap<String, usize> = FlatMap::new();
    assert!(map.is_empty());
    assert_eq!(map.capacity(), 0);
    assert_eq!(map.bucket_count(), 0);
    assert_eq!(map.get("missing"), None);
    assert_eq!(map.remove("missing"), None);
    assert!(map.try_reserve(0).is_ok());
    assert_eq!(map.bucket_count(), 0);

    // Fill to exact 3/4 capacity of 8 buckets (6 entries).
    for i in 0..6 {
        assert_eq!(map.insert(format!("k{i}"), i), None);
    }
    assert_eq!(map.bucket_count(), 8);
    assert_eq!(map.capacity(), 6);
    // Overwriting when full must not grow the table.
    assert_eq!(map.insert(String::from("k3"), 33), Some(3));
    assert_eq!(map.bucket_count(), 8);
    assert_eq!(map.get("k3"), Some(&33));
    assert_eq!(map.get_key_value("k3").map(|(k, &v)| (k.as_str(), v)), Some(("k3", 33)));
    assert!(map.contains_key("k3"));
    if let Some(v) = map.get_mut("k3") {
        *v = 333;
    }
    assert_eq!(map.get("k3"), Some(&333));

    // Repeated remove + insert cycles must never grow due to tombstones.
    for round in 0..500 {
        let old_key = format!("k{}", round % 6);
        let _ = map.remove(old_key.as_str());
        let _ = map.insert(old_key, round + 1000);
    }
    assert_eq!(map.bucket_count(), 8);

    // Overflowing try_reserve preserves existing entries.
    assert!(map.try_reserve(usize::MAX).is_err());
    assert_eq!(map.len(), 6);

    // Grow across many rehashes and shrink back down.
    let mut big: FlatMap<usize, usize> = FlatMap::new();
    for i in 0..2_000 {
        assert_eq!(big.insert(i, i * 3 + 1), None);
    }
    assert_eq!(big.len(), 2_000);
    for i in 0..2_000 {
        assert_eq!(big.get(&i), Some(&(i * 3 + 1)));
    }
    for i in 0..1_996 {
        assert_eq!(big.remove(&i), Some(i * 3 + 1));
    }
    big.shrink_to_fit();
    assert_eq!(big.bucket_count(), 8);
    for i in 1_996..2_000 {
        assert_eq!(big.get(&i), Some(&(i * 3 + 1)));
    }
    big.clear();
    assert!(big.is_empty());
    assert_eq!(big.bucket_count(), 8);
    big.shrink_to_fit();
    assert_eq!(big.bucket_count(), 0);
}

#[test]
fn flat_map_collisions_zero_hash_wraparound_and_retain() {
    // Test raw hash 0 (encoded to NonZeroU64::MIN) and wrap-around from slot 7.
    for raw_hash in [0u64, 7u64, 42u64] {
        let mut map: FlatMap<u32, u32, ConstBuildHasher> =
            FlatMap::with_hasher(ConstBuildHasher(raw_hash));
        for k in 0..6 {
            assert_eq!(map.insert(k, k * 10), None);
        }
        assert_eq!(map.bucket_count(), 8);
        assert_eq!(map.remove(&2), Some(20));
        assert_eq!(map.remove(&0), Some(0));
        assert_eq!(map.remove(&5), Some(50));
        for k in [1, 3, 4] {
            assert_eq!(map.get(&k), Some(&(k * 10)));
        }
        for k in [0, 2, 5, 6] {
            assert_eq!(map.get(&k), None);
        }
        assert_eq!(map.insert(6, 60), None);
        assert_eq!(map.get(&6), Some(&60));
    }

    // `retain` on a cluster wrapping across bucket 7 -> 0 must visit every entry
    // exactly once even while backward-shift pulls entries across the boundary.
    let mut wrap: FlatMap<usize, usize, ConstBuildHasher> =
        FlatMap::with_hasher(ConstBuildHasher(7));
    for k in 0..6 {
        wrap.insert(k, k);
    }
    let mut visits = [0usize; 6];
    wrap.retain(|&k, v| {
        visits[k] += 1;
        *v += 100;
        k % 2 == 1
    });
    assert_eq!(visits, [1; 6]);
    assert_eq!(wrap.len(), 3);
    for k in 0..6 {
        let expected = if k % 2 == 1 { Some(k + 100) } else { None };
        assert_eq!(wrap.get(&k).copied(), expected);
    }
}

#[test]
fn flat_map_entry_api_and_oracle_differential() {
    let mut map: FlatMap<&str, i32> = FlatMap::new();
    // Inspecting a vacant entry without inserting must not allocate.
    match map.entry("ghost") {
        Entry::Vacant(v) => assert_eq!(v.into_key(), "ghost"),
        Entry::Occupied(_) => panic!("expected vacant"),
    }
    assert_eq!(map.bucket_count(), 0);

    *map.entry("a").or_insert(1) += 2;
    assert_eq!(map.get("a"), Some(&3));
    map.entry("a").and_modify(|v| *v *= 10).or_insert(99);
    assert_eq!(map.get("a"), Some(&30));
    assert_eq!(*map.entry("b").or_insert_with(|| 7), 7);
    assert_eq!(*map.entry("cd").or_insert_with_key(|k| k.len() as i32), 2);
    assert_eq!(*map.entry("z").or_default(), 0);
    if let Entry::Occupied(mut o) = map.entry("b") {
        assert_eq!(*o.key(), "b");
        assert_eq!(*o.get(), 7);
        assert_eq!(o.insert(70), 7);
        assert_eq!(o.remove_entry(), ("b", 70));
    } else {
        panic!("expected occupied");
    }
    assert_eq!(map.get("b"), None);

    // Differential check against std::collections::HashMap under heavy collisions.
    let mut flat: FlatMap<u32, u32, LowBitsBuildHasher> = FlatMap::with_hasher(LowBitsBuildHasher);
    let mut std_map: HashMap<u32, u32> = HashMap::new();
    let mut rng: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next_u32 = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng >> 32) as u32
    };
    for step in 0..1_500u32 {
        let key = next_u32() % 64;
        match next_u32() % 5 {
            0 | 1 => {
                assert_eq!(flat.insert(key, step), std_map.insert(key, step));
            }
            2 => {
                assert_eq!(flat.remove(&key), std_map.remove(&key));
            }
            3 => {
                let fv = flat.entry(key).and_modify(|v| *v ^= step).or_insert(step);
                let sv = std_map.entry(key).and_modify(|v| *v ^= step).or_insert(step);
                assert_eq!(*fv, *sv);
            }
            _ => {
                assert_eq!(flat.get(&key), std_map.get(&key));
            }
        }
        if step % 120 == 0 {
            let cut = next_u32() % 32;
            flat.retain(|&k, _| k % 32 != cut);
            std_map.retain(|&k, _| k % 32 != cut);
        }
        assert_eq!(flat.len(), std_map.len());
    }
    assert_eq!(flat.iter().len(), std_map.len());
    for (k, v) in &std_map {
        assert_eq!(flat.get(k), Some(v));
    }
    let collected: HashMap<u32, u32> = flat.into_iter().collect();
    assert_eq!(collected, std_map);
}

#[test]
fn flat_set_operations() {
    let mut set: FlatSet<String> = FlatSet::from([String::from("a"), String::from("b")]);
    assert!(set.contains("a"));
    assert_eq!(set.get("b").map(String::as_str), Some("b"));
    assert!(!set.insert(String::from("a")));
    assert!(set.insert(String::from("c")));
    assert!(set.remove("b"));
    assert_eq!(set.take("c").as_deref(), Some("c"));
    assert_eq!(set.len(), 1);
    assert!(set.try_reserve(usize::MAX).is_err());

    let mut keyed: FlatSet<KeyById> = FlatSet::new();
    assert!(keyed.replace(KeyById { id: 1, tag: "v1" }).is_none());
    let prev = keyed.replace(KeyById { id: 1, tag: "v2" }).unwrap();
    assert_eq!(prev.tag, "v1");
    assert_eq!(keyed.get(&KeyById { id: 1, tag: "" }).unwrap().tag, "v2");
    keyed.retain(|k| k.id != 1);
    assert!(keyed.is_empty());
    keyed.shrink_to_fit();
    assert_eq!(keyed.capacity(), 0);
}

#[test]
fn memchr_family_all_alignments_and_borrow_trap() {
    assert_eq!(memchr(b'a', b""), None);
    assert_eq!(memchr2(b'a', b'b', b""), None);
    assert_eq!(memchr3(b'a', b'b', b'c', b""), None);
    assert_eq!(memrchr(b'a', b""), None);
    assert_eq!(memrchr2(b'a', b'b', b""), None);
    assert_eq!(memrchr3(b'a', b'b', b'c', b""), None);

    // Exhaustive position and start-alignment check across 0..=32 bytes.
    let mut backing = [b'.'; 48];
    for align in 0..8 {
        for len in 0..=32 {
            backing[align..align + len].fill(b'.');
            let slice = &backing[align..align + len];
            assert_eq!(memchr(b'x', slice), None);
            assert_eq!(memrchr(b'x', slice), None);
            for pos in 0..len {
                backing[align + pos] = b'x';
                let s = &backing[align..align + len];
                assert_eq!(memchr(b'x', s), Some(pos));
                assert_eq!(memrchr(b'x', s), Some(pos));
                assert_eq!(memchr2(b'y', b'x', s), Some(pos));
                assert_eq!(memrchr2(b'y', b'x', s), Some(pos));
                assert_eq!(memchr3(b'z', b'y', b'x', s), Some(pos));
                assert_eq!(memrchr3(b'z', b'y', b'x', s), Some(pos));
                backing[align + pos] = b'.';
            }
        }
    }

    // Multiple matches in one 8-byte word (earliest forward, latest reverse).
    let w = b"..a.b.c.";
    assert_eq!(memchr2(b'b', b'a', w), Some(2));
    assert_eq!(memrchr2(b'b', b'a', w), Some(4));
    assert_eq!(memchr3(b'c', b'b', b'a', w), Some(2));
    assert_eq!(memrchr3(b'c', b'b', b'a', w), Some(6));

    // Mycroft borrow trap: `0x00` followed by `0x01` must NOT produce a false
    // positive at lane 1 in reverse search.
    for needle in [0x00u8, 0x01, 0x7f, 0x80, 0xfe, 0xff] {
        let mut buf = [needle ^ 0x02; 8];
        buf[0] = needle;
        buf[1] = needle ^ 0x01;
        assert_eq!(memrchr(needle, &buf), Some(0), "needle={needle:#x}");
        assert_eq!(memchr(needle, &buf), Some(0), "needle={needle:#x}");
    }

    // Substring search (forward and reverse).
    assert_eq!(memmem(b"", b""), Some(0));
    assert_eq!(rmemmem(b"", b""), Some(0));
    assert_eq!(memmem(b"abc", b""), Some(0));
    assert_eq!(rmemmem(b"abc", b""), Some(3));
    assert_eq!(memmem(b"ab", b"abc"), None);
    assert_eq!(rmemmem(b"ab", b"abc"), None);
    assert_eq!(memmem(b"abc", b"b"), Some(1));
    assert_eq!(rmemmem(b"ababa", b"b"), Some(3));
    assert_eq!(memmem(b"aaaa", b"aa"), Some(0));
    assert_eq!(rmemmem(b"aaaa", b"aa"), Some(2));
    assert_eq!(memmem(b"axxxb_ayyyb_azzzb", b"ayyyb"), Some(6));
    assert_eq!(rmemmem(b"axxxb_ayyyb_ayyyb", b"ayyyb"), Some(12));
    assert_eq!(memmem(b"0123456789abcdef", b"ef"), Some(14));
    assert_eq!(rmemmem(b"ef23456789abcdef", b"ef"), Some(14));
    assert_eq!(memmem(b"ef23456789abcdef", b"ef"), Some(0));
}

#[test]
fn bitflags_macro_semantics_and_traits() {
    bitflags! {
        /// File access permissions.
        #[repr(transparent)]
        #[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
        pub struct Perm: u8 {
            const NONE = 0;
            /// Read permission.
            const READ = 1 << 0;
            const WRITE = 1 << 1;
            const EXEC = 1 << 2;
            const RW = Self::READ.bits() | Self::WRITE.bits();
        }

        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        struct CustomDefault: u16 {
            const A = 1 << 0;
            const B = 1 << 1;
        }

        #[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
        struct EmptyFlags: u32 {}
    }

    impl Default for CustomDefault {
        fn default() -> Self {
            Self::B
        }
    }

    const ALL: Perm = Perm::all();
    const RW_CONST: Perm = Perm::READ.union(Perm::WRITE);
    assert_eq!(size_of::<Perm>(), 1);
    assert_eq!(Perm::default(), Perm::empty());
    assert_eq!(CustomDefault::default(), CustomDefault::B);
    assert_eq!(EmptyFlags::all().bits(), 0);
    assert!(EmptyFlags::empty().is_all());
    assert_eq!(ALL.bits(), 0b111);
    assert_eq!(RW_CONST, Perm::RW);
    assert!(Perm::empty().is_empty());
    assert!(ALL.is_all());
    assert!(!Perm::RW.is_all());

    assert_eq!(Perm::from_bits(0b101), Some(Perm::READ | Perm::EXEC));
    assert_eq!(Perm::from_bits(0b1000), None);
    assert_eq!(Perm::from_bits_truncate(0b1101), Perm::READ | Perm::EXEC);
    let mut retained = Perm::from_bits_retain(0b1000_0001);
    assert_eq!(retained.bits(), 0b1000_0001);
    assert!(retained.contains_unknown_bits());
    assert!(!Perm::READ.contains_unknown_bits());
    retained.truncate();
    assert_eq!(retained, Perm::READ);

    let mut f = Perm::READ;
    assert!(f.contains(Perm::READ));
    assert!(f.contains(Perm::empty()));
    assert!(!f.contains(Perm::RW));
    assert!(f.intersects(Perm::RW));
    assert!(!f.intersects(Perm::empty()));
    f.insert(Perm::WRITE);
    assert_eq!(f, Perm::RW);
    f.toggle(Perm::WRITE | Perm::EXEC);
    assert_eq!(f, Perm::READ | Perm::EXEC);
    f.set(Perm::WRITE, true);
    f.set(Perm::READ, false);
    assert_eq!(f, Perm::WRITE | Perm::EXEC);
    f.remove(Perm::EXEC);
    assert_eq!(f, Perm::WRITE);

    assert_eq!(Perm::RW & (Perm::WRITE | Perm::EXEC), Perm::WRITE);
    assert_eq!(Perm::RW ^ (Perm::WRITE | Perm::EXEC), Perm::READ | Perm::EXEC);
    assert_eq!(Perm::all() - Perm::WRITE, Perm::READ | Perm::EXEC);
    assert_eq!(!Perm::READ, Perm::WRITE | Perm::EXEC);

    let mut op = Perm::READ;
    op |= Perm::WRITE;
    op &= Perm::WRITE | Perm::EXEC;
    op ^= Perm::EXEC;
    op -= Perm::WRITE;
    assert_eq!(op, Perm::EXEC);
    op.clear();
    assert!(op.is_empty());

    let collected: Perm = [Perm::READ, Perm::EXEC].into_iter().collect();
    assert_eq!(collected, Perm::READ | Perm::EXEC);
    let mut ext = Perm::empty();
    ext.extend([Perm::WRITE, Perm::EXEC]);
    assert_eq!(ext, Perm::WRITE | Perm::EXEC);

    let names: Vec<&str> = Perm::all().iter_names().map(|(n, _)| n).collect();
    assert_eq!(names, vec!["READ", "WRITE", "EXEC"]);

    let mut set = FlatSet::new();
    assert!(set.insert(Perm::READ));
    assert!(!set.insert(Perm::READ));
    assert!(format!("{:?}", Perm::READ).contains("Perm"));
}

#[test]
fn panic_safety_clear_and_retain() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    struct PanicDrop {
        should_panic: bool,
        drops: Rc<Cell<usize>>,
    }

    impl Drop for PanicDrop {
        fn drop(&mut self) {
            self.drops.set(self.drops.get() + 1);
            if self.should_panic && !std::thread::panicking() {
                panic!("drop panic");
            }
        }
    }

    // FlatMap::clear must empty all remaining slots even if a Drop panics mid-chain.
    let map_drops = Rc::new(Cell::new(0));
    let mut map: FlatMap<u32, PanicDrop, ConstBuildHasher> =
        FlatMap::with_hasher(ConstBuildHasher(7));
    for k in 0..5 {
        assert!(
            map.insert(
                k,
                PanicDrop {
                    should_panic: k == 1,
                    drops: Rc::clone(&map_drops),
                },
            )
            .is_none()
        );
    }
    assert!(catch_unwind(AssertUnwindSafe(|| map.clear())).is_err());
    assert_eq!(map_drops.get(), 5);
    assert!(map.is_empty());
    assert_eq!(map.bucket_count(), 8);
    assert_eq!(map.iter().len(), 0);
    for k in 0..5 {
        assert!(map.get(&k).is_none());
    }
    assert!(
        map.insert(
            99,
            PanicDrop {
                should_panic: false,
                drops: Rc::clone(&map_drops),
            },
        )
        .is_none()
    );
    assert_eq!(map.len(), 1);
    drop(map);
    assert_eq!(map_drops.get(), 6);

    // SmallBuf::retain_mut must compact remaining unvisited elements on predicate panic.
    let buf_drops = Rc::new(Cell::new(0));
    let mut buf: SmallBuf<Tracked, 4> = SmallBuf::new();
    for id in 0..4 {
        buf.push(Tracked::new(id, &buf_drops));
    }
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            buf.retain_mut(|t| match t.id {
                0 => false,
                1 => true,
                2 => panic!("predicate panic"),
                _ => true,
            });
        }))
        .is_err()
    );
    assert_eq!(buf_drops.get(), 1);
    let ids: Vec<u32> = buf.iter().map(|t| t.id).collect();
    assert_eq!(ids, vec![1, 2, 3]);
    drop(buf);
    assert_eq!(buf_drops.get(), 4);

    // SmallVec::retain_mut must shift unvisited suffix back without duplicating elements.
    let mut sv: SmallVec<i32, 4> = SmallVec::from([1, 2, 3, 4]);
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            sv.retain_mut(|x| match *x {
                1 => false,
                2 => true,
                3 => panic!("predicate panic"),
                _ => true,
            });
        }))
        .is_err()
    );
    assert_eq!(sv, [2, 3, 4]);
}

#[test]
fn bitflags_iter_names_overlap_and_cfg_forwarding() {
    bitflags! {
        #[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
        struct Overlap: u8 {
            const A = 1 << 0;
            const AB = (1 << 0) | (1 << 1);
        }

        #[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
        struct Gated: u8 {
            /// Always enabled flag.
            #[cfg(all())]
            const ON = 1 << 0;
            /// Disabled flag whose initializer is never compiled.
            #[cfg(any())]
            const OFF = DOES_NOT_EXIST;
            /// Stacked cfg attributes (ANDed, so disabled).
            #[cfg(all())]
            #[cfg(any())]
            const ALSO_OFF = ALSO_DOES_NOT_EXIST;
            #[deprecated = "still compiled under allow(deprecated)"]
            #[cfg(all())]
            const LEGACY = 1 << 2;
        }
    }

    let both: Vec<&str> = Overlap::AB.iter_names().map(|(n, _)| n).collect();
    assert_eq!(both, vec!["A", "AB"]);
    let only_a: Vec<&str> = Overlap::A.iter_names().map(|(n, _)| n).collect();
    assert_eq!(only_a, vec!["A"]);

    assert_eq!(Gated::all().bits(), 0b101);
    assert_eq!(Gated::from_bits(0b111), None);
    let gated_names: Vec<&str> = Gated::all().iter_names().map(|(n, _)| n).collect();
    assert_eq!(gated_names, vec!["ON", "LEGACY"]);
}

#[test]
fn bitflags_from_name_iter_and_numeric_fmt() {
    use rune_alloc::{FlagsIter, FlagsIterNames};

    bitflags! {
        #[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
        struct Mode: u8 {
            const ZERO = 0;
            const A = 1 << 0;
            const B = 1 << 1;
            const C = 1 << 2;
            const AB = Self::A.bits() | Self::B.bits();
            #[cfg(any())]
            const OFF = DOES_NOT_EXIST;
        }
    }

    const FROM_B: Option<Mode> = Mode::from_name("B");
    const FROM_ZERO: Option<Mode> = Mode::from_name("ZERO");
    const FROM_AB: Option<Mode> = Mode::from_name("AB");
    const FROM_EMPTY: Option<Mode> = Mode::from_name("");
    const FROM_OFF: Option<Mode> = Mode::from_name("OFF");
    const FROM_MISSING: Option<Mode> = Mode::from_name("D");
    assert_eq!(FROM_B, Some(Mode::B));
    assert_eq!(FROM_ZERO, Some(Mode::ZERO));
    assert_eq!(FROM_AB, Some(Mode::AB));
    assert_eq!(FROM_EMPTY, None);
    assert_eq!(FROM_OFF, None);
    assert_eq!(FROM_MISSING, None);

    const MIXED: Mode = Mode::from_bits_retain(Mode::A.bits() | Mode::C.bits() | 0x80);
    const CONST_NAMES: FlagsIterNames<Mode> = MIXED.iter_names();
    const CONST_VALS: FlagsIter<Mode> = MIXED.iter();
    const CONST_REM_BITS: u8 = MIXED.iter_names().remaining().bits();
    assert_eq!(CONST_REM_BITS, MIXED.bits());

    let mut names = CONST_NAMES;
    assert_eq!(names.remaining(), &MIXED);
    assert_eq!(names.next(), Some(("A", Mode::A)));
    assert_eq!(names.remaining().bits(), Mode::C.bits() | 0x80);
    assert_eq!(names.next(), Some(("C", Mode::C)));
    assert_eq!(names.remaining().bits(), 0x80);
    assert_eq!(names.next(), None);
    assert_eq!(names.remaining().bits(), 0x80);

    let vals: Vec<Mode> = CONST_VALS.collect();
    assert_eq!(vals, vec![Mode::A, Mode::C, Mode::from_bits_retain(0x80)]);
    let via_into: Vec<Mode> = MIXED.into_iter().collect();
    assert_eq!(via_into, vals);
    assert_eq!(via_into.into_iter().collect::<Mode>(), MIXED);
    assert_eq!(Mode::empty().iter().next(), None);
    assert_eq!(Mode::empty().into_iter().next(), None);
    assert_eq!(Mode::empty().iter_names().next(), None);

    assert_eq!(format!("{:b}", Mode::A | Mode::C), "101");
    assert_eq!(format!("{:o}", Mode::all()), "7");
    assert_eq!(format!("{:x}", Mode::from_bits_retain(0x2a)), "2a");
    assert_eq!(format!("{:X}", Mode::from_bits_retain(0x2a)), "2A");
    assert_eq!(format!("{:#04x}", Mode::A), "0x01");
}

#[test]
fn small_buf_clear_and_truncate_drop_remaining_elements_on_drop_panic() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    struct PanicDrop {
        id: u32,
        should_panic: bool,
        drops: Rc<Cell<usize>>,
    }

    impl PanicDrop {
        fn new(id: u32, should_panic: bool, drops: &Rc<Cell<usize>>) -> Self {
            Self {
                id,
                should_panic,
                drops: Rc::clone(drops),
            }
        }
    }

    impl Drop for PanicDrop {
        fn drop(&mut self) {
            self.drops.set(self.drops.get() + 1);
            if self.should_panic && !std::thread::panicking() {
                panic!("drop panic");
            }
        }
    }

    // Inline clear() must drop remaining trailing elements when a Drop panics.
    let clear_drops = Rc::new(Cell::new(0));
    let mut buf: SmallBuf<PanicDrop, 5> = SmallBuf::new();
    for id in 0..5 {
        buf.push(PanicDrop::new(id, id == 1, &clear_drops));
    }
    assert!(!buf.spilled());
    assert!(catch_unwind(AssertUnwindSafe(|| buf.clear())).is_err());
    assert_eq!(clear_drops.get(), 5);
    assert_eq!(buf.len(), 0);
    assert!(!buf.spilled());
    buf.push(PanicDrop::new(99, false, &clear_drops));
    assert_eq!(buf.len(), 1);
    assert_eq!(buf[0].id, 99);
    assert!(!buf.spilled());
    assert_eq!(clear_drops.get(), 5);
    drop(buf);
    assert_eq!(clear_drops.get(), 6);

    // Inline truncate(2) must drop remaining trailing elements and keep 0..2.
    let trunc_drops = Rc::new(Cell::new(0));
    let mut trunc_buf: SmallBuf<PanicDrop, 5> = SmallBuf::new();
    for id in 0..5 {
        trunc_buf.push(PanicDrop::new(id, id == 2, &trunc_drops));
    }
    assert!(!trunc_buf.spilled());
    assert!(catch_unwind(AssertUnwindSafe(|| trunc_buf.truncate(2))).is_err());
    assert_eq!(trunc_drops.get(), 3);
    assert_eq!(trunc_buf.len(), 2);
    assert!(!trunc_buf.spilled());
    let kept: Vec<u32> = trunc_buf.iter().map(|item| item.id).collect();
    assert_eq!(kept, vec![0, 1]);
    drop(trunc_buf);
    assert_eq!(trunc_drops.get(), 5);
}
