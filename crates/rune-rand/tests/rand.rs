//! Integration tests for `rune-rand`: OS entropy, deterministic PRNGs, Lemire ranges,
//! Fisher-Yates shuffling, and RFC 9562 UUID v4 formatting and parsing.

#![forbid(unsafe_code)]

use std::ops::Bound;

use rune_rand::{
    EntropyError, HYPHENATED_LEN, RngCore, SplitMix64, Uuid, UuidError, WyRand, Xoshiro256StarStar,
};

#[cfg(any(
    all(
        target_os = "linux",
        any(target_env = "gnu", target_env = "musl", target_env = "ohos")
    ),
    target_os = "android",
    target_os = "dragonfly",
    target_os = "illumos",
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    windows,
))]
mod os_entropy {
    use rune_rand::{
        HYPHENATED_LEN, SplitMix64, Uuid, WyRand, Xoshiro256StarStar, fill_os_random, os_u32,
        os_u64,
    };

    #[test]
    fn empty_buffer_succeeds() {
        let mut empty = [];
        fill_os_random(&mut empty).expect("filling an empty buffer must succeed");
    }

    #[test]
    fn fills_nonzero_distinct_buffers_and_scalars() {
        let mut a = [0u8; 32];
        let mut b = [0u8; 32];
        fill_os_random(&mut a).expect("first fill_os_random failed");
        fill_os_random(&mut b).expect("second fill_os_random failed");
        assert_ne!(a, [0u8; 32]);
        assert_ne!(b, [0u8; 32]);
        assert_ne!(a, b);

        let _ = os_u32().expect("os_u32 failed");
        let x = os_u64().expect("first os_u64 failed");
        let y = os_u64().expect("second os_u64 failed");
        assert_ne!(x, y);
    }

    #[test]
    fn fills_large_buffers_across_chunk_boundaries() {
        let mut buf = vec![0u8; 1024];
        fill_os_random(&mut buf).expect("1024-byte fill_os_random failed");

        let chunks: Vec<&[u8]> = buf.chunks_exact(256).collect();
        assert_eq!(chunks.len(), 4);
        for (i, chunk) in chunks.iter().enumerate() {
            assert_ne!(*chunk, [0u8; 256].as_slice(), "chunk {i} remained all zero");
            for (j, other) in chunks.iter().enumerate().skip(i + 1) {
                assert_ne!(chunk, other, "chunks {i} and {j} unexpectedly matched");
            }
        }

        let mut odd = vec![0u8; 777];
        fill_os_random(&mut odd).expect("777-byte fill_os_random failed");
        assert_ne!(&odd[..256], [0u8; 256].as_slice());
        assert_ne!(&odd[256..512], [0u8; 256].as_slice());
        assert_ne!(&odd[512..768], [0u8; 256].as_slice());
    }

    #[test]
    fn prngs_seed_from_os_entropy() {
        let _ = SplitMix64::from_os_entropy().expect("SplitMix64 OS seed failed");
        let _ = WyRand::from_os_entropy().expect("WyRand OS seed failed");
        let _ = Xoshiro256StarStar::from_os_entropy().expect("Xoshiro256StarStar OS seed failed");
    }

    #[test]
    fn uuid_v4_has_valid_nibbles_and_round_trips() {
        let mut first = None;
        for _ in 0..32 {
            let uuid = Uuid::new_v4().expect("Uuid::new_v4 failed");
            assert_eq!(uuid.version_num(), 4);
            assert_eq!(uuid.as_bytes()[6] >> 4, 4);
            assert!(uuid.is_rfc9562_variant());
            assert_eq!(uuid.as_bytes()[8] & 0xC0, 0x80);

            let mut buf = [0u8; HYPHENATED_LEN];
            let text = uuid.encode_hyphenated(&mut buf);
            assert_eq!(text.len(), HYPHENATED_LEN);
            assert!(text.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'));
            assert!(!text.bytes().any(|b| b.is_ascii_uppercase()));
            assert_eq!(Uuid::parse_str(text), Ok(uuid));
            assert_eq!(text.parse::<Uuid>(), Ok(uuid));
            assert_eq!(uuid.to_string(), text);

            if let Some(prev) = first {
                assert_ne!(prev, uuid);
            } else {
                first = Some(uuid);
            }
        }
    }
}

#[cfg(target_arch = "wasm32")]
#[test]
fn wasm_entropy_defaults_unsupported_and_honors_hook() {
    use rune_rand::{fill_os_random, set_wasm_entropy_hook};

    fn fake_fill(dest: &mut [u8]) -> Result<(), EntropyError> {
        dest.fill(0xA5);
        Ok(())
    }

    set_wasm_entropy_hook(None);
    let mut buf = [0u8; 16];
    assert_eq!(fill_os_random(&mut buf), Err(EntropyError::Unsupported));

    set_wasm_entropy_hook(Some(fake_fill));
    fill_os_random(&mut buf).expect("registered wasm hook should succeed");
    assert_eq!(buf, [0xA5; 16]);

    set_wasm_entropy_hook(None);
    assert_eq!(fill_os_random(&mut buf), Err(EntropyError::Unsupported));
}

fn take_four<R: RngCore>(rng: &mut R) -> [u64; 4] {
    [rng.next_u64(), rng.next_u64(), rng.next_u64(), rng.next_u64()]
}

#[test]
fn splitmix64_determinism_and_vectors() {
    let mut a = SplitMix64::new(0);
    let mut b = SplitMix64::new(0);
    let expected = [
        0xe220_a839_7b1d_cdaf,
        0x6e78_9e6a_a1b9_65f4,
        0x06c4_5d18_8009_454f,
        0xf88b_b8a8_724c_81ec,
    ];
    assert_eq!(take_four(&mut a), expected);
    assert_eq!(take_four(&mut b), expected);
    assert_ne!(SplitMix64::new(1).next_u64(), expected[0]);
}

#[test]
fn wyrand_determinism_and_vectors() {
    let mut a = WyRand::new(0);
    let mut b = a.clone();
    let expected = [
        0x111c_b3a7_8f59_a58e,
        0xceab_d938_ff4e_856d,
        0x61fb_5131_8f47_d2a4,
        0x78bd_03c4_9190_9760,
    ];
    assert_eq!(take_four(&mut a), expected);
    assert_eq!(take_four(&mut b), expected);
    assert_ne!(WyRand::new(1).next_u64(), expected[0]);

    let mut c = WyRand::new(0);
    assert_eq!(c.next_u32(), (expected[0] >> 32) as u32);
}

#[test]
fn xoshiro_determinism_vectors_and_zero_state_guard() {
    let mut a = Xoshiro256StarStar::new(0);
    let expected = [
        0x99ec_5f36_cb75_f2b4,
        0xbf6e_1f78_4956_452a,
        0x1a5f_849d_4933_e6e0,
        0x6aa5_94f1_262d_2d2c,
    ];
    assert_eq!(take_four(&mut a), expected);

    let mut zeroed = Xoshiro256StarStar::from_state([0, 0, 0, 0]);
    assert_eq!(zeroed, Xoshiro256StarStar::new(0));
    assert_eq!(take_four(&mut zeroed), expected);

    let mut custom = Xoshiro256StarStar::from_state([1, 2, 3, 4]);
    assert_ne!(take_four(&mut custom), expected);
}

#[test]
fn fill_bytes_matches_little_endian_words() {
    for len in [0usize, 1, 7, 8, 9, 13, 16, 19] {
        let mut words_rng = WyRand::new(99);
        let mut expected = Vec::new();
        while expected.len() < len {
            expected.extend_from_slice(&words_rng.next_u64().to_le_bytes());
        }
        expected.truncate(len);

        let mut bytes_rng = WyRand::new(99);
        let mut actual = vec![0xCCu8; len];
        bytes_rng.fill_bytes(&mut actual);
        assert_eq!(actual, expected, "mismatch for length {len}");
    }
}

#[test]
fn range_bounds_floats_and_bools() {
    let mut wy = WyRand::new(7);
    let mut xo = Xoshiro256StarStar::new(7);

    assert_eq!(wy.gen_below_u64(1), 0);
    assert_eq!(wy.gen_below_usize(1), 0);
    assert_eq!(wy.gen_range_u64(42..43), 42);
    assert_eq!(wy.gen_range_u64(42..=42), 42);
    assert_eq!(xo.gen_range_usize(9..10), 9);

    let mut seen_true = false;
    let mut seen_false = false;
    let mut buckets = [0u32; 3];
    for _ in 0..3_000 {
        let v = wy.gen_range_u64(10..20);
        assert!(v >= 10 && v < 20);
        let inc = xo.gen_range_u64(10..=20);
        assert!(inc >= 10 && inc <= 20);
        let hi = wy.gen_range_u64((u64::MAX - 3)..=u64::MAX);
        assert!(hi >= u64::MAX - 3);
        let u = xo.gen_range_usize(5..12);
        assert!(u >= 5 && u < 12);
        let small = wy.gen_range_usize(..=3);
        assert!(small <= 3);

        buckets[wy.gen_range_usize(0..3)] += 1;

        let f32_val = wy.gen_f32();
        assert!(f32_val >= 0.0 && f32_val < 1.0);
        let f64_val = xo.gen_f64();
        assert!(f64_val >= 0.0 && f64_val < 1.0);

        if xo.gen_bool() {
            seen_true = true;
        } else {
            seen_false = true;
        }
    }
    assert!(seen_true && seen_false);
    for (idx, count) in buckets.iter().enumerate() {
        assert!(
            *count > 800 && *count < 1_200,
            "bucket {idx} skewed: {count}",
        );
    }

    let full_a = wy.gen_range_u64(0..=u64::MAX);
    let full_b = wy.gen_range_u64(..);
    assert_ne!(full_a, full_b);
}

#[test]
#[should_panic(expected = "empty range")]
fn empty_u64_range_panics() {
    let mut rng = WyRand::new(1);
    let _ = rng.gen_range_u64(5..5);
}

#[test]
#[should_panic(expected = "empty range")]
fn zero_excluded_end_panics() {
    let mut rng = WyRand::new(1);
    let _ = rng.gen_range_u64(0..0);
}

#[test]
#[should_panic(expected = "overflowed")]
fn excluded_max_start_panics() {
    let mut rng = WyRand::new(1);
    let _ = rng.gen_range_u64((Bound::Excluded(u64::MAX), Bound::Unbounded));
}

#[test]
#[should_panic(expected = "upper bound")]
fn zero_bound_panics() {
    let mut rng = WyRand::new(1);
    let _ = rng.gen_below_u64(0);
}

#[test]
#[should_panic(expected = "empty range")]
fn inverted_usize_range_panics() {
    let mut rng = Xoshiro256StarStar::new(1);
    let _ = rng.gen_range_usize((Bound::Included(3), Bound::Excluded(2)));
}

#[test]
fn shuffle_preserves_elements_and_is_deterministic() {
    let mut wy_empty: [i32; 0] = [];
    WyRand::new(1).shuffle(&mut wy_empty);
    let mut single = [42i32];
    WyRand::new(1).shuffle(&mut single);
    assert_eq!(single, [42]);

    let ordered: Vec<u32> = (0..32).collect();
    let mut s1 = ordered.clone();
    let mut s2 = ordered.clone();
    WyRand::new(123).shuffle(&mut s1);
    WyRand::new(123).shuffle(&mut s2);
    assert_eq!(s1, s2);
    assert_ne!(s1, ordered);
    s1.sort_unstable();
    assert_eq!(s1, ordered);

    let mut x1 = ordered.clone();
    Xoshiro256StarStar::new(456).shuffle(&mut x1);
    assert_ne!(x1, ordered);
    x1.sort_unstable();
    assert_eq!(x1, ordered);
}

#[test]
fn uuid_from_random_bytes_masks_only_version_and_variant() {
    let lo = Uuid::from_random_bytes_v4([0x00; 16]);
    assert_eq!(lo.as_bytes()[6], 0x40);
    assert_eq!(lo.as_bytes()[8], 0x80);
    assert_eq!(lo.as_bytes()[0], 0x00);
    assert_eq!(lo.as_bytes()[15], 0x00);
    assert_eq!(lo.version_num(), 4);
    assert!(lo.is_rfc9562_variant());

    let hi = Uuid::from_random_bytes_v4([0xFF; 16]);
    assert_eq!(hi.as_bytes()[6], 0x4F);
    assert_eq!(hi.as_bytes()[8], 0xBF);
    assert_eq!(hi.as_bytes()[0], 0xFF);
    assert_eq!(hi.as_bytes()[15], 0xFF);
    assert_eq!(hi.version_num(), 4);
    assert!(hi.is_rfc9562_variant());
}

#[test]
fn uuid_format_and_parse_round_trip() {
    let bytes = [
        0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54, 0x32,
        0x10,
    ];
    let uuid = Uuid::from_bytes(bytes);
    assert_eq!(uuid, Uuid(bytes));
    assert_eq!(uuid.into_bytes(), bytes);
    assert_eq!(Uuid::from_u128(uuid.as_u128()), uuid);
    assert!(!uuid.is_nil());

    let mut buf = [0u8; HYPHENATED_LEN];
    let formatted = uuid.encode_hyphenated(&mut buf);
    assert_eq!(formatted, "01234567-89ab-cdef-fedc-ba9876543210");
    assert_eq!(format!("{uuid}"), "01234567-89ab-cdef-fedc-ba9876543210");
    assert_eq!(
        format!("{uuid:?}"),
        "Uuid(\"01234567-89ab-cdef-fedc-ba9876543210\")"
    );

    assert_eq!(
        Uuid::parse_str("01234567-89ab-cdef-fedc-ba9876543210"),
        Ok(uuid)
    );
    assert_eq!(
        Uuid::parse_str("01234567-89AB-CDEF-FEDC-BA9876543210"),
        Ok(uuid)
    );

    assert!(Uuid::nil().is_nil());
    assert_eq!(
        Uuid::nil().encode_hyphenated(&mut buf),
        "00000000-0000-0000-0000-000000000000"
    );
}

#[test]
fn uuid_parse_rejects_malformed_and_non_ascii_without_panicking() {
    assert_eq!(
        Uuid::parse_str(""),
        Err(UuidError::InvalidLength { found: 0 })
    );
    assert_eq!(
        Uuid::parse_str("01234567-89ab-cdef-fedc-ba987654321"),
        Err(UuidError::InvalidLength { found: 35 })
    );
    assert_eq!(
        Uuid::parse_str("01234567-89ab-cdef-fedc-ba98765432100"),
        Err(UuidError::InvalidLength { found: 37 })
    );
    assert_eq!(
        Uuid::parse_str("0123456789abcdeffedcba9876543210"),
        Err(UuidError::InvalidLength { found: 32 })
    );
    assert_eq!(
        Uuid::parse_str("01234567_89ab-cdef-fedc-ba9876543210"),
        Err(UuidError::InvalidHyphen { index: 8 })
    );
    assert_eq!(
        Uuid::parse_str("01234567-89ab-cdef-fedc-ba987654321g"),
        Err(UuidError::InvalidHexByte { index: 35 })
    );

    // 36-byte UTF-8 inputs containing multi-byte code points must not panic.
    let all_accented = "\u{00E9}".repeat(18);
    assert_eq!(all_accented.len(), HYPHENATED_LEN);
    assert_eq!(
        Uuid::parse_str(&all_accented),
        Err(UuidError::InvalidHexByte { index: 0 })
    );
    assert_eq!(
        Uuid::parse_str("01234567-89ab-cdef-fedc-ba98765432\u{00E9}"),
        Err(UuidError::InvalidHexByte { index: 34 })
    );
    assert_eq!(
        Uuid::parse_str("01234567-89ab-cdef-fedc-ba9876543\u{20AC}"),
        Err(UuidError::InvalidHexByte { index: 33 })
    );
    assert_eq!(
        Uuid::parse_str("01234567-89ab-cdef-fedc-ba987654\u{1F600}"),
        Err(UuidError::InvalidHexByte { index: 32 })
    );
    assert_eq!(
        Uuid::parse_str("0123456\u{00E9}89ab-cdef-fedc-ba9876543210"),
        Err(UuidError::InvalidHexByte { index: 7 })
    );
    assert_eq!(
        Uuid::parse_str("01234567\u{00E9}9ab-cdef-fedc-ba9876543210"),
        Err(UuidError::InvalidHyphen { index: 8 })
    );
}

#[test]
fn error_types_implement_display_and_core_error() {
    let errors: [&dyn core::error::Error; 6] = [
        &EntropyError::Unsupported,
        &EntropyError::Os(0),
        &EntropyError::Os(22),
        &EntropyError::Unavailable,
        &UuidError::InvalidLength { found: 3 },
        &UuidError::InvalidHyphen { index: 8 },
    ];
    for err in errors {
        assert!(!err.to_string().is_empty());
    }
    assert!(!UuidError::InvalidHexByte { index: 0 }.to_string().is_empty());

    #[cfg(feature = "std")]
    {
        let io_err = std::io::Error::from(EntropyError::Unsupported);
        assert_eq!(io_err.kind(), std::io::ErrorKind::Unsupported);
    }
}
