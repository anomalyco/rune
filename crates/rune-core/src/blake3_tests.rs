use super::{Hash, Hasher, hash};

fn official_input(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

const OFFICIAL_VECTORS: &[(usize, &str)] = &[
    (
        0,
        "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
    ),
    (
        1,
        "2d3adedff11b61f14c886e35afa036736dcd87a74d27b5c1510225d0f592e213",
    ),
    (
        3,
        "e1be4d7a8ab5560aa4199eea339849ba8e293d55ca0a81006726d184519e647f",
    ),
    (
        63,
        "e9bc37a594daad83be9470df7f7b3798297c3d834ce80ba85d6e207627b7db7b",
    ),
    (
        64,
        "4eed7141ea4a5cd4b788606bd23f46e212af9cacebacdc7d1f4c6dc7f2511b98",
    ),
    (
        65,
        "de1e5fa0be70df6d2be8fffd0e99ceaa8eb6e8c93a63f2d8d1c30ecb6b263dee",
    ),
    (
        1023,
        "10108970eeda3eb932baac1428c7a2163b0e924c9a9e25b35bba72b28f70bd11",
    ),
    (
        1024,
        "42214739f095a406f3fc83deb889744ac00df831c10daa55189b5d121c855af7",
    ),
    (
        1025,
        "d00278ae47eb27b34faecf67b4fe263f82d5412916c1ffd97c8cb7fb814b8444",
    ),
    (
        2048,
        "e776b6028c7cd22a4d0ba182a8bf62205d2ef576467e838ed6f2529b85fba24a",
    ),
    (
        2049,
        "5f4d72f40d7a5f82b15ca2b2e44b1de3c2ef86c426c95c1af0b6879522563030",
    ),
    (
        4096,
        "015094013f57a5277b59d8475c0501042c0b642e531b0a1c8f58d2163229e969",
    ),
    (
        102400,
        "bc3e3d41a1146b069abffad3c0d44860cf664390afce4d9661f7902e7943e085",
    ),
];

#[test]
fn official_test_vectors_oneshot_and_streaming() {
    for &(len, expected) in OFFICIAL_VECTORS {
        let input = official_input(len);
        let oneshot = hash(&input);
        assert_eq!(
            oneshot.to_hex().as_str(),
            expected,
            "oneshot mismatch for len={len}"
        );
        assert_eq!(
            oneshot.to_string(),
            expected,
            "Display mismatch for len={len}"
        );
        assert_eq!(&*oneshot.to_hex(), expected, "Deref mismatch for len={len}");

        let mut single = Hasher::new();
        single.update(&input);
        assert_eq!(
            single.finalize(),
            oneshot,
            "single-update mismatch for len={len}"
        );
    }
}

#[test]
fn streaming_chunk_splits_match_oneshot_across_4chunk_boundaries() {
    // Cover block boundaries (64), chunk boundaries (1024), 4-chunk SIMD boundaries (4096),
    // unaligned splits, and >100 KiB multi-subtree inputs.
    for &(len, expected) in &[
        (0, OFFICIAL_VECTORS[0].1),
        (65, OFFICIAL_VECTORS[5].1),
        (1024, OFFICIAL_VECTORS[7].1),
        (1025, OFFICIAL_VECTORS[8].1),
        (2049, OFFICIAL_VECTORS[10].1),
        (4096, OFFICIAL_VECTORS[11].1),
        (102400, OFFICIAL_VECTORS[12].1),
    ] {
        let input = official_input(len);
        for &step in &[1usize, 7, 63, 64, 65, 513, 1024, 4096, 4097, 8193] {
            let mut hasher = Hasher::new();
            for piece in input.chunks(step) {
                hasher.update(piece);
            }
            let digest = hasher.finalize();
            assert_eq!(
                digest.to_hex().as_str(),
                expected,
                "streaming mismatch for len={len}, step={step}"
            );
            // `finalize` must be non-destructive.
            assert_eq!(hasher.finalize(), digest);
        }
    }
}

#[test]
fn hash_roundtrip_and_reset() {
    let input = official_input(5000);
    let expected = hash(&input);
    let roundtrip = Hash::from_bytes(*expected.as_bytes());
    assert_eq!(roundtrip, expected);
    assert_eq!(roundtrip.to_hex()[..16], expected.to_hex()[..16]);

    let mut hasher = Hasher::new();
    hasher.update(&input[..1234]);
    let mid = hasher.finalize();
    assert_eq!(mid, hash(&input[..1234]));
    hasher.update(&input[1234..]);
    assert_eq!(hasher.finalize(), expected);

    hasher.reset();
    assert_eq!(hasher.finalize(), hash(b""));
}
