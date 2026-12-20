use std::collections::HashSet;
use std::hash::Hasher;

use rune_core::tok::TextStyle;

use super::{HASH_K0, HASH_K1, HASH_K2, HASH_K3, KeyHasher, text_hash};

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
        assert_eq!(
            base,
            hash_slice(&buf),
            "hash must be deterministic for len={len}"
        );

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
    assert_eq!(
        boundary_set.len(),
        5,
        "write boundary framing must produce distinct hashes"
    );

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
            assert_ne!(
                alt, base,
                "text_hash missed edit at pos={pos} in len={len} string"
            );
        }
    }
}
#[test]
fn key_hasher_resists_operand_swap_lane_swap_and_zero_trap_collisions() {
    // Regression check for the symmetric operand-swap ASCII counterexample.
    let mut padded_a = [b' '; 48];
    padded_a[..9].copy_from_slice(b"Line 244:");
    padded_a[32..48].copy_from_slice(b"dAPdAaPpdAPdAaPp");
    let mut padded_b = [b' '; 48];
    padded_b[..9].copy_from_slice(b"Line 244:");
    padded_b[32..48].copy_from_slice(b"X5596463X5596463");
    let direct_b = b"X5596463X55964630123456789abcdef";
    let direct_a = b"dAPdAaPpdAPdAaPp0123456789abcdef";
    let sample_hashes: HashSet<u64> = [
        hash_slice(&padded_a),
        hash_slice(&padded_b),
        hash_slice(direct_a),
        hash_slice(direct_b),
    ]
    .into_iter()
    .collect();
    assert_eq!(
        sample_hashes.len(),
        4,
        "symmetric ASCII counterexamples must produce distinct hashes"
    );

    // Algebraic attacks on 32-byte chunks: swapping multiplication factors, swapping the two
    // 16-byte halves, and forcing zero-product operands must never collide.
    let init_s0 = HASH_K0;
    let init_s1 = HASH_K1;
    for i in 0..64u64 {
        let w0 = i.wrapping_mul(0x9e37_79b9_7f4a_7c15).wrapping_add(7);
        let w1 = i.wrapping_mul(0xbf58_476d_1ce4_e5b9).wrapping_add(11);
        let w2 = i.wrapping_mul(0x94d0_49bb_1331_11eb).wrapping_add(13);
        let w3 = i.wrapping_mul(0xa076_1d64_78bd_642f).wrapping_add(17);

        let pack = |a: u64, b: u64, c: u64, d: u64| {
            let mut out = [0u8; 32];
            out[0..8].copy_from_slice(&a.to_le_bytes());
            out[8..16].copy_from_slice(&b.to_le_bytes());
            out[16..24].copy_from_slice(&c.to_le_bytes());
            out[24..32].copy_from_slice(&d.to_le_bytes());
            out
        };

        let base = hash_slice(&pack(w0, w1, w2, w3));

        // Swap the two factors of lane 0's folded_mul so the 128-bit product is identical.
        let w0_swap = init_s0 ^ w1.wrapping_add(HASH_K2);
        let w1_swap = (init_s0 ^ w0).wrapping_sub(HASH_K2);
        if (w0_swap, w1_swap) != (w0, w1) {
            assert_ne!(
                hash_slice(&pack(w0_swap, w1_swap, w2, w3)),
                base,
                "lane-0 factor swap collided at i={i}"
            );
        }

        // Swap the two factors of lane 1's folded_mul.
        let w2_swap = init_s1 ^ w3.wrapping_add(HASH_K3);
        let w3_swap = (init_s1 ^ w2).wrapping_sub(HASH_K3);
        if (w2_swap, w3_swap) != (w2, w3) {
            assert_ne!(
                hash_slice(&pack(w0, w1, w2_swap, w3_swap)),
                base,
                "lane-1 factor swap collided at i={i}"
            );
        }

        // Swap old XOR-salted factors and swap 16-byte halves.
        assert_ne!(
            hash_slice(&pack(
                w1 ^ init_s0 ^ HASH_K2,
                w0 ^ init_s0 ^ HASH_K2,
                w2,
                w3
            )),
            base,
            "XOR-salted swap collided at i={i}"
        );
        assert_ne!(
            hash_slice(&pack(w2, w3, w0, w1)),
            base,
            "16-byte half swap collided at i={i}"
        );

        // Zero-trap: force f0 == 0 via w0 == init_s0 or w1 == -HASH_K2 and verify the other lane still changes hash.
        assert_ne!(
            hash_slice(&pack(init_s0, w1, w2, w3)),
            hash_slice(&pack(init_s0, w1 ^ 1, w2, w3)),
            "zero-trap on w0 masked w1 change at i={i}"
        );
        let neg_k2 = 0u64.wrapping_sub(HASH_K2);
        assert_ne!(
            hash_slice(&pack(w0, neg_k2, w2, w3)),
            hash_slice(&pack(w0 ^ 1, neg_k2, w2, w3)),
            "zero-trap on w1 (-HASH_K2) masked w0 change at i={i}"
        );
        assert_ne!(
            hash_slice(&pack(w0, HASH_K2, w2, w3)),
            hash_slice(&pack(w0 ^ 1, HASH_K2, w2, w3)),
            "zero-trap on w1 (HASH_K2) masked w0 change at i={i}"
        );

        // Short (<=16-byte) early branch: zero-trap on both factors and factor swap must not collide.
        let mut short = [0u8; 16];
        let mut short_alt = [0u8; 16];
        short[0..8].copy_from_slice(&HASH_K0.to_le_bytes());
        short[8..16].copy_from_slice(&w1.to_le_bytes());
        short_alt[0..8].copy_from_slice(&HASH_K0.to_le_bytes());
        short_alt[8..16].copy_from_slice(&(w1 ^ 1).to_le_bytes());
        assert_ne!(
            hash_slice(&short),
            hash_slice(&short_alt),
            "short-path zero-trap on first lane masked second lane at i={i}"
        );
        let k1_len = HASH_K1 ^ 16;
        short[0..8].copy_from_slice(&w0.to_le_bytes());
        short[8..16].copy_from_slice(&k1_len.to_le_bytes());
        short_alt[0..8].copy_from_slice(&(w0 ^ 1).to_le_bytes());
        short_alt[8..16].copy_from_slice(&k1_len.to_le_bytes());
        assert_ne!(
            hash_slice(&short),
            hash_slice(&short_alt),
            "short-path zero-trap on second lane masked first lane at i={i}"
        );
        short[0..8].copy_from_slice(&w0.to_le_bytes());
        short[8..16].copy_from_slice(&w1.to_le_bytes());
        short_alt[0..8].copy_from_slice(&(w1 ^ HASH_K1 ^ 16 ^ HASH_K0).to_le_bytes());
        short_alt[8..16].copy_from_slice(&(w0 ^ HASH_K0 ^ HASH_K1 ^ 16).to_le_bytes());
        assert_ne!(
            hash_slice(&short),
            hash_slice(&short_alt),
            "short-path factor swap collided at i={i}"
        );
    }

    // Regression: single-bit ASCII difference followed by an attacker-chosen 16-byte tail must
    // never erase accumulated lane state (neither via folded_mul collisions nor zero factors).
    let tail_a = format!("{:<40}?Dkm=M{{6", "Line 1523215:");
    let tail_b = format!("{:<40}?Dkm=M{{6", "Line 1523217:");
    assert_ne!(
        hash_slice(tail_a.as_bytes()),
        hash_slice(tail_b.as_bytes()),
        "48-byte ASCII tail pair must not collide"
    );

    // Generalized zero-factor tail and multi-chunk state-erasure checks.
    let mut z48_a = [b' '; 48];
    let mut z48_b = [b' '; 48];
    z48_a[..13].copy_from_slice(b"Line 1523215:");
    z48_b[..13].copy_from_slice(b"Line 1523217:");
    z48_a[40..48].copy_from_slice(&HASH_K2.to_le_bytes());
    z48_b[40..48].copy_from_slice(&HASH_K2.to_le_bytes());
    assert_ne!(
        hash_slice(&z48_a),
        hash_slice(&z48_b),
        "tail word equal to HASH_K2 must not erase accumulated s0 state"
    );

    let mut z64_a = [0u8; 64];
    let mut z64_b = [0u8; 64];
    z64_a[0] = 1;
    z64_b[0] = 2;
    z64_a[40..48].copy_from_slice(&HASH_K2.to_le_bytes());
    z64_b[40..48].copy_from_slice(&HASH_K2.to_le_bytes());
    z64_a[56..64].copy_from_slice(&HASH_K3.to_le_bytes());
    z64_b[56..64].copy_from_slice(&HASH_K3.to_le_bytes());
    assert_ne!(
        hash_slice(&z64_a),
        hash_slice(&z64_b),
        "second-chunk zero-factor words must not erase first-chunk state"
    );

    let mut z16_tail = [0u8; 16];
    z16_tail[8..16].copy_from_slice(&(HASH_K1 ^ 16).to_le_bytes());
    let mut seq_a = KeyHasher::default();
    seq_a.write(b"prefix_a");
    seq_a.write(&z16_tail);
    let mut seq_b = KeyHasher::default();
    seq_b.write(b"prefix_b");
    seq_b.write(&z16_tail);
    assert_ne!(
        seq_a.finish(),
        seq_b.finish(),
        "short-path zero-factor write must not erase prior hasher state"
    );
}

#[test]
fn key_hasher_additive_lane_mixer_resists_k1_k2_k3_and_negated_constant_sweeps() {
    let pack32 = |a: u64, b: u64, c: u64, d: u64| {
        let mut out = [0u8; 32];
        out[0..8].copy_from_slice(&a.to_le_bytes());
        out[8..16].copy_from_slice(&b.to_le_bytes());
        out[16..24].copy_from_slice(&c.to_le_bytes());
        out[24..32].copy_from_slice(&d.to_le_bytes());
        out
    };
    let pack16 = |a: u64, b: u64| {
        let mut out = [0u8; 16];
        out[0..8].copy_from_slice(&a.to_le_bytes());
        out[8..16].copy_from_slice(&b.to_le_bytes());
        out
    };

    for i in 0..64u64 {
        let bit = 1u64 << i;
        let w0 = i.wrapping_mul(0x9e37_79b9_7f4a_7c15).wrapping_add(3);
        let w1 = i.wrapping_mul(0xbf58_476d_1ce4_e5b9).wrapping_add(5);
        let w2 = i.wrapping_mul(0x94d0_49bb_1331_11eb).wrapping_add(7);
        let w3 = i.wrapping_mul(0xa076_1d64_78bd_642f).wrapping_add(11);

        // 32-byte loop and 17..31-byte remainder: w1 in {HASH_K2, -HASH_K2}
        for w1_trap in [HASH_K2, HASH_K2.wrapping_neg()] {
            assert_ne!(
                hash_slice(&pack32(w0, w1_trap, w2, w3)),
                hash_slice(&pack32(w0 ^ bit, w1_trap, w2, w3)),
                "32-byte w1 trap ({w1_trap:#x}) masked w0 bit {i}"
            );
            let mut r24_a = [0u8; 24];
            let mut r24_b = [0u8; 24];
            r24_a[0..8].copy_from_slice(&w0.to_le_bytes());
            r24_a[8..16].copy_from_slice(&w1_trap.to_le_bytes());
            r24_a[16..24].copy_from_slice(&w3.to_le_bytes());
            r24_b[0..8].copy_from_slice(&(w0 ^ bit).to_le_bytes());
            r24_b[8..16].copy_from_slice(&w1_trap.to_le_bytes());
            r24_b[16..24].copy_from_slice(&w3.to_le_bytes());
            assert_ne!(
                hash_slice(&r24_a),
                hash_slice(&r24_b),
                "24-byte w1 trap ({w1_trap:#x}) masked w0 bit {i}"
            );
        }

        // 32-byte loop and 17..31-byte remainder: w3 in {HASH_K3, -HASH_K3}
        for w3_trap in [HASH_K3, HASH_K3.wrapping_neg()] {
            assert_ne!(
                hash_slice(&pack32(w0, w1, w2, w3_trap)),
                hash_slice(&pack32(w0, w1, w2 ^ bit, w3_trap)),
                "32-byte w3 trap ({w3_trap:#x}) masked w2 bit {i}"
            );
            let mut r24_a = [0u8; 24];
            let mut r24_b = [0u8; 24];
            r24_a[0..8].copy_from_slice(&w0.to_le_bytes());
            r24_a[8..16].copy_from_slice(&w2.to_le_bytes());
            r24_a[16..24].copy_from_slice(&w3_trap.to_le_bytes());
            r24_b[0..8].copy_from_slice(&w0.to_le_bytes());
            r24_b[8..16].copy_from_slice(&(w2 ^ bit).to_le_bytes());
            r24_b[16..24].copy_from_slice(&w3_trap.to_le_bytes());
            assert_ne!(
                hash_slice(&r24_a),
                hash_slice(&r24_b),
                "24-byte w3 trap ({w3_trap:#x}) masked w2 bit {i}"
            );
        }

        // <=16-byte path: b in {HASH_K1, -HASH_K1, 16 - HASH_K1}
        for b_trap in [HASH_K1, HASH_K1.wrapping_neg(), 16u64.wrapping_sub(HASH_K1)] {
            assert_ne!(
                hash_slice(&pack16(w0, b_trap)),
                hash_slice(&pack16(w0 ^ bit, b_trap)),
                "16-byte b trap ({b_trap:#x}) masked a bit {i}"
            );
            let mut seq_a = KeyHasher::default();
            seq_a.write(&w0.to_le_bytes());
            seq_a.write(&pack16(w2, b_trap));
            let mut seq_b = KeyHasher::default();
            seq_b.write(&(w0 ^ bit).to_le_bytes());
            seq_b.write(&pack16(w2, b_trap));
            assert_ne!(
                seq_a.finish(),
                seq_b.finish(),
                "16-byte sequential b trap ({b_trap:#x}) erased prior state bit {i}"
            );
        }
    }
}

#[test]
fn span_hash_layout_distinguishes_every_layout_field_and_ignores_paint_only_fields() {
    use rune_core::color::Color;

    use crate::Span;

    let hash_span = |s: &Span| {
        let mut h = KeyHasher::default();
        s.hash_layout(&mut h);
        h.finish()
    };

    let base = Span::new(2, 9);
    let base_h = hash_span(&base);

    // Paint-only fields and `bg_pad` when `bg` is `None` do not alter the hash.
    assert_eq!(hash_span(&Span { color: Some(Color::WHITE), ..base.clone() }), base_h);
    assert_eq!(hash_span(&Span { bg_pad: 7.5, ..base.clone() }), base_h);
    assert_eq!(
        hash_span(&Span { bg: Some(Color::WHITE), bg_pad: 2.0, ..base.clone() }),
        hash_span(&Span { bg: Some(Color::BLACK), bg_pad: 2.0, ..base.clone() }),
    );
    assert_eq!(
        hash_span(&Span { underline: Some(Color::WHITE), ..base.clone() }),
        hash_span(&Span { underline: Some(Color::BLACK), ..base.clone() }),
    );

    // Every layout-affecting change (including None vs Some(0.0), bg None vs Some(pad=0), and -0.0)
    // must stay distinct and agree with `layout_attr_key` parity.
    let variants: [(&str, Span); 14] = [
        ("base", base.clone()),
        ("start", Span { start: 3, ..base.clone() }),
        ("end", Span { end: 10, ..base.clone() }),
        ("mono", Span { mono: true, ..base.clone() }),
        ("italic", Span { italic: true, ..base.clone() }),
        ("weight_zero", Span { weight: Some(0.0), ..base.clone() }),
        ("weight_neg_zero", Span { weight: Some(-0.0), ..base.clone() }),
        ("weight_600", Span { weight: Some(600.0), ..base.clone() }),
        ("size_zero", Span { size: Some(0.0), ..base.clone() }),
        ("size_neg_zero", Span { size: Some(-0.0), ..base.clone() }),
        ("size_14", Span { size: Some(14.0), ..base.clone() }),
        ("bg_pad_zero", Span { bg: Some(Color::WHITE), bg_pad: 0.0, ..base.clone() }),
        ("bg_pad_two", Span { bg: Some(Color::WHITE), bg_pad: 2.0, ..base.clone() }),
        ("underline", Span { underline: Some(Color::WHITE), ..base }),
    ];
    let mut seen = HashSet::with_capacity(variants.len());
    for (label, sp) in &variants {
        assert!(seen.insert(hash_span(sp)), "hash_layout collision for {label}");
    }
}
