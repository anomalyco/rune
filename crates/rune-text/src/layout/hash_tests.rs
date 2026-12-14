use std::collections::HashSet;
use std::hash::Hasher;

use rune_core::tok::TextStyle;

use super::{KeyHasher, text_hash};

fn hash_slice(bytes: &[u8]) -> u64 {
    let mut h = KeyHasher::default();
    h.write(bytes);
    h.finish()
}

#[test]
fn key_hasher_distinguishes_every_single_bit_flip_across_short_exact_32_and_long_inputs() {
    let lengths = [
        0usize, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 23, 24, 31, 32, 33, 47, 48, 63, 64, 65, 391,
        400,
    ];
    for len in lengths {
        let mut buf: Vec<u8> = (0..len).map(|i| ((i * 37 + 13) & 0xff) as u8).collect();
        let base = hash_slice(&buf);
        assert_eq!(base, hash_slice(&buf), "hash must be deterministic for len={len}");

        let mut seen = HashSet::with_capacity(len * 8 + 1);
        seen.insert(base);
        for offset in 0..len {
            for bit in 0..8u8 {
                buf[offset] ^= 1u8 << bit;
                let flipped = hash_slice(&buf);
                buf[offset] ^= 1u8 << bit;
                assert_ne!(
                    flipped, base,
                    "single-bit flip at len={len} offset={offset} bit={bit} collided with base"
                );
                assert!(
                    seen.insert(flipped),
                    "single-bit flip at len={len} offset={offset} bit={bit} collided with another flip"
                );
            }
        }
    }
}

#[test]
fn key_hasher_distinguishes_zero_lengths_write_boundaries_and_text_hashes() {
    // Distinct lengths of all-zero buffers (0..=64 bytes) must all produce unique hashes.
    let mut zero_hashes = HashSet::with_capacity(65);
    for len in 0..=64usize {
        let zeros = vec![0u8; len];
        assert!(
            zero_hashes.insert(hash_slice(&zeros)),
            "zero-filled buffer of len={len} collided"
        );
    }

    // Distinct write() chunk boundaries must mix length and never collapse.
    let mut h_ab_c = KeyHasher::default();
    h_ab_c.write(b"ab");
    h_ab_c.write(b"c");
    let mut h_a_bc = KeyHasher::default();
    h_a_bc.write(b"a");
    h_a_bc.write(b"bc");
    let mut h_empty_abc = KeyHasher::default();
    h_empty_abc.write(b"");
    h_empty_abc.write(b"abc");
    let boundary_set: HashSet<u64> = [
        hash_slice(b"abc"),
        h_ab_c.finish(),
        h_a_bc.finish(),
        h_empty_abc.finish(),
        hash_slice(b""),
    ]
    .into_iter()
    .collect();
    assert_eq!(boundary_set.len(), 5, "write boundary framing must produce distinct hashes");

    // End-to-end text_hash sensitivity across short, exact-32B, and 400B strings.
    let style = TextStyle::new(14.0, 400.0);
    for len in [12usize, 32, 400] {
        let mut bytes = vec![b'a'; len];
        let base_str = std::str::from_utf8(&bytes).unwrap();
        let base = text_hash(base_str, &[], style, 1.0, None);
        for pos in [0, len / 2, len - 1] {
            bytes[pos] = b'b';
            let alt_str = std::str::from_utf8(&bytes).unwrap();
            let alt = text_hash(alt_str, &[], style, 1.0, None);
            bytes[pos] = b'a';
            assert_ne!(alt, base, "text_hash missed edit at pos={pos} in len={len} string");
        }
    }
}
