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

#[test]
fn compress_4_chunks_matches_scalar_across_u32_counter_boundary() {
    let mut batch = [0u8; super::BATCH_LEN];
    for (i, byte) in batch.iter_mut().enumerate() {
        *byte = ((i * 131 + 17) & 0xff) as u8;
    }
    let base = u64::from(u32::MAX) - 1;
    let cvs = super::compress_4_chunks(&batch, base);
    for (lane, cv) in cvs.iter().enumerate() {
        let start = lane * super::CHUNK_LEN;
        let expected = super::hash_chunk(&batch[start..start + super::CHUNK_LEN], base + lane as u64, false);
        assert_eq!(*cv, expected, "lane {lane} mismatch across u32 counter wraparound");
    }
}

#[test]
fn multi_megabyte_oneshot_and_prefixed_match_streaming_and_vectors() {
    let one_mib_plus = official_input(1_048_577);
    let expected_1m = "2f053cd7472cf0cd2f9adaf45c1180255b91b9a865404a63671a0ee5f792ed33";
    assert_eq!(hash(&one_mib_plus).to_hex().as_str(), expected_1m);

    let payload = official_input(1_835_008);
    let expected_payload = "8d77bd1a07c8be03823a468cc2c147604fcce46b660f2bd5950732999669e5ac";
    let expected_prefixed = "9d6f51c2df502da33c08aebca908e57b8ae1ed79e64eda95bf9c1943164676c3";
    assert_eq!(hash(&payload).to_hex().as_str(), expected_payload);

    // Exact `ImageCache::load` layout: 13-byte domain prefix followed by 1.75 MiB payload
    // (leaves `chunk_counter == 1` — odd, non-power-of-two aligned — when entering parallel batches).
    let mut prefixed = Hasher::new();
    prefixed.update(b"rune-encoded\0");
    prefixed.update(&payload);
    let digest = prefixed.finalize();
    assert_eq!(digest.to_hex().as_str(), expected_prefixed);
    assert_eq!(prefixed.finalize(), digest, "finalize stays non-destructive");

    // Compare against 1024-byte streaming updates, which strictly bypass the parallel batch path.
    let mut streamed = Hasher::new();
    streamed.update(b"rune-encoded\0");
    for piece in payload.chunks(super::CHUNK_LEN) {
        streamed.update(piece);
    }
    assert_eq!(digest, streamed.finalize());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn parallel_stripe_merging_matches_serial_for_unaligned_bases_and_workers() {
    let data = official_input(16 * super::CHUNK_LEN + 65 * super::BATCH_LEN + 4096);
    for &prefix_chunks in &[0usize, 1, 2, 3, 7, 15] {
        for &batches in &[2usize, 3, 4, 7, 17] {
            for &tail_len in &[1usize, 1024, 3085] {
                let prefix_len = prefix_chunks * super::CHUNK_LEN;
                let batch_bytes = batches * super::BATCH_LEN;
                let slice = &data[..prefix_len + batch_bytes + tail_len];
                let expected = hash(slice);

                let max_w = batches.min(super::parallel::MAX_PARALLEL_WORKERS);
                for workers in 2..=max_w {
                    let mut h = Hasher::new();
                    h.update(&slice[..prefix_len]);
                    if prefix_len > 0 {
                        // Flush the final full prefix chunk as non-root since `tail_len >= 1`.
                        let chunk_cv = h.chunk_state.output(false);
                        let total = h.chunk_state.chunk_counter + 1;
                        h.add_chunk_cv(chunk_cv, total);
                        h.chunk_state = super::ChunkState::new(total);
                    }
                    assert_eq!(h.chunk_state.len(), 0);
                    h.update_batches_parallel(&slice[prefix_len..prefix_len + batch_bytes], batches, workers);
                    h.update(&slice[prefix_len + batch_bytes..]);
                    assert_eq!(
                        h.finalize(),
                        expected,
                        "mismatch prefix_chunks={prefix_chunks} batches={batches} tail={tail_len} workers={workers}"
                    );
                }
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn parallel_workers_stays_serial_below_one_mib_threshold() {
    assert_eq!(super::parallel::workers(0), 1);
    assert_eq!(super::parallel::workers(1), 1);
    assert_eq!(super::parallel::workers(super::parallel::PARALLEL_MIN_BYTES / super::BATCH_LEN - 1), 1);
    assert!(super::parallel::workers(super::parallel::PARALLEL_MIN_BYTES / super::BATCH_LEN) <= super::parallel::MAX_PARALLEL_WORKERS);
}
