//! Conformance, round-trip, real-asset, scratch-reuse, streaming, and adversarial tests for
//! `rune-deflate` (RFC 1951 / RFC 1950 / RFC 1952).

use rune_deflate::{
    Adler32, Crc32, DEFAULT_LEVEL, DeflateError, DeflateScratch, InflateScratch, adler32,
    compress_gzip, compress_gzip_with_scratch, compress_raw, compress_raw_into,
    compress_raw_with_scratch, compress_zlib, compress_zlib_with_scratch, crc32, crc32_combine,
    decompress_gzip, decompress_gzip_limit, decompress_gzip_stream_with_scratch,
    decompress_gzip_with_scratch, decompress_raw, decompress_raw_into, decompress_raw_limit,
    decompress_raw_with_scratch, decompress_zlib, decompress_zlib_limit,
    decompress_zlib_with_scratch, inflate_raw_stream,
};

struct BitPacker {
    out: Vec<u8>,
    buf: u64,
    len: u32,
}

impl BitPacker {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            buf: 0,
            len: 0,
        }
    }

    fn push(&mut self, val: u32, n: u32) {
        self.buf |= u64::from(val) << self.len;
        self.len += n;
        while self.len >= 8 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf >>= 8;
            self.len -= 8;
        }
    }

    fn push_msb(&mut self, val: u32, n: u32) {
        let rev = val.reverse_bits() >> (32 - n);
        self.push(rev, n);
    }

    fn finish(mut self) -> Vec<u8> {
        if self.len > 0 {
            self.out.push((self.buf & 0xff) as u8);
        }
        self.out
    }
}

fn prng_bytes(len: usize, mut seed: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        out.push(((z ^ (z >> 31)) & 0xff) as u8);
    }
    out
}

fn build_fixed_zero_bomb(zero_bytes: usize) -> Vec<u8> {
    assert!(zero_bytes >= 1);
    let mut p = BitPacker::new();
    p.push(1, 1); // BFINAL = 1
    p.push(1, 2); // BTYPE = 01 (fixed)
    p.push_msb(0b0011_0000, 8); // literal 0x00
    let mut remaining = zero_bytes - 1;
    while remaining >= 258 {
        p.push_msb(0b1100_0101, 8); // symbol 285 -> length 258
        p.push(0, 5); // symbol 0 -> distance 1
        remaining -= 258;
    }
    while remaining >= 3 {
        let chunk = remaining.min(10);
        let sym = 257 + (chunk - 3);
        p.push_msb((sym - 256) as u32, 7);
        p.push(0, 5);
        remaining -= chunk;
    }
    for _ in 0..remaining {
        p.push_msb(0b0011_0000, 8);
    }
    p.push_msb(0, 7); // EOB (256)
    p.finish()
}

#[test]
fn known_answer_checksums_and_incremental() {
    assert_eq!(crc32(b""), 0x0000_0000);
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    assert_eq!(crc32(b"Hello, world!"), 0xEBE6_C6E6);

    assert_eq!(adler32(b""), 0x0000_0001);
    assert_eq!(adler32(b"123456789"), 0x091E_01DE);
    assert_eq!(adler32(b"Hello, world!"), 0x205E_048A);

    // Exercise slicing-by-16/slicing-by-8 and Adler-32 NMAX=5552 boundaries.
    let data = prng_bytes(20_000, 0x1234);
    let full_crc = crc32(&data);
    let full_adler = adler32(&data);

    let mut ch = Crc32::new();
    let mut ah = Adler32::new();
    for step in [
        1usize, 3, 7, 8, 9, 15, 16, 17, 24, 31, 32, 33, 1024, 5552, 5553,
    ] {
        ch.reset();
        ah.reset();
        for chunk in data.chunks(step) {
            ch.update(chunk);
            ah.update(chunk);
        }
        assert_eq!(ch.checksum(), full_crc, "crc32 step={step}");
        assert_eq!(ah.checksum(), full_adler, "adler32 step={step}");
    }

    let split = 7_331;
    let c1 = crc32(&data[..split]);
    let c2 = crc32(&data[split..]);
    let mut resumed = Crc32::from_checksum(c1);
    resumed.update(&data[split..]);
    assert_eq!(resumed.finalize(), full_crc);
    assert_eq!(crc32_combine(c1, c2, (data.len() - split) as u64), full_crc);
    assert_eq!(crc32_combine(c1, 0, 0), c1);

    let mut combined = Crc32::from_checksum(c1);
    combined.combine(c2, (data.len() - split) as u64);
    assert_eq!(combined.finalize(), full_crc);

    let a1 = adler32(&data[..split]);
    let mut a_resumed = Adler32::from_checksum(a1);
    a_resumed.update(&data[split..]);
    assert_eq!(a_resumed.finalize(), full_adler);

    // Worst-case 0xff bytes across multiple NMAX windows (verifies no u32 overflow).
    let ff = vec![0xffu8; 5_552 * 3 + 19];
    let mut a = 1u64;
    let mut b = 0u64;
    for &byte in &ff {
        a = (a + u64::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    assert_eq!(adler32(&ff), ((b << 16) | a) as u32);
}

fn crc32_bitwise(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[test]
fn crc32_vectors_lengths_alignments_and_streaming() {
    let vectors: &[(&[u8], u32)] = &[
        (b"", 0x0000_0000),
        (b"a", 0xE8B7_BE43),
        (b"abc", 0x3524_41C2),
        (b"123456789", 0xCBF4_3926),
        (b"Hello, world!", 0xEBE6_C6E6),
        (b"The quick brown fox jumps over the lazy dog", 0x414F_A339),
        (&[0x00; 32], 0x190A_55AD),
        (&[0xff; 32], 0xFF6C_AB0B),
    ];
    for &(input, expected) in vectors {
        assert_eq!(crc32_bitwise(input), expected);
        assert_eq!(crc32(input), expected);
    }

    #[repr(align(16))]
    struct Aligned([u8; 256 + 16]);

    let mut buf = Aligned([0u8; 256 + 16]);
    let sample = prng_bytes(buf.0.len(), 0xC0FF_EE42);
    buf.0.copy_from_slice(&sample);

    // Every length 0..=256 across all 17 starting offsets (0..=16) so 16-byte, 8-byte, and
    // 1-byte tails are exercised on aligned and unaligned slices.
    for offset in 0..=16 {
        for len in 0..=256 {
            let slice = &buf.0[offset..offset + len];
            let expected = crc32_bitwise(slice);
            assert_eq!(crc32(slice), expected, "offset={offset} len={len}");
        }
    }

    // Split updates and `crc32_combine` at every boundary on an unaligned 256-byte slice.
    let unaligned = &buf.0[3..3 + 256];
    let expected = crc32_bitwise(unaligned);
    for split in 0..=unaligned.len() {
        let (head, tail) = unaligned.split_at(split);
        let mut hasher = Crc32::new();
        hasher.update(head);
        hasher.update(tail);
        assert_eq!(hasher.finalize(), expected, "split={split}");
        assert_eq!(
            crc32_combine(crc32(head), crc32(tail), tail.len() as u64),
            expected,
            "combine split={split}"
        );
    }

    // Irregular streaming chunk sizes including empty, sub-8, 8..15, exact-16, and >16 slices.
    let mut hasher = Crc32::new();
    let mut pos = 0usize;
    for &n in [0usize, 1, 15, 16, 3, 8, 9, 17, 7, 24, 31, 32, 33, 12, 48]
        .iter()
        .cycle()
    {
        if pos == unaligned.len() {
            break;
        }
        let end = (pos + n).min(unaligned.len());
        hasher.update(&unaligned[pos..end]);
        pos = end;
    }
    assert_eq!(hasher.finalize(), expected);
}

#[test]
fn known_answer_rfc_vectors() {
    let empty_raw = [0x03, 0x00];
    let empty_zlib = [0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01];
    let empty_gzip = [
        0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0a, 0x03, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    assert_eq!(decompress_raw(&empty_raw), Ok(Vec::new()));
    assert_eq!(decompress_zlib(&empty_zlib), Ok(Vec::new()));
    assert_eq!(decompress_gzip(&empty_gzip), Ok(Vec::new()));
    assert_eq!(compress_zlib(b"", DEFAULT_LEVEL), empty_zlib);
    assert_eq!(
        compress_gzip(b"", 9),
        [
            0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x03, 0x03, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ]
    );

    let hello_raw = [
        0xf3, 0x48, 0xcd, 0xc9, 0xc9, 0xd7, 0x51, 0x28, 0xcf, 0x2f, 0xca, 0x49, 0x51, 0x04, 0x00,
    ];
    let hello_zlib = [
        0x78, 0x9c, 0xf3, 0x48, 0xcd, 0xc9, 0xc9, 0xd7, 0x51, 0x28, 0xcf, 0x2f, 0xca, 0x49, 0x51,
        0x04, 0x00, 0x20, 0x5e, 0x04, 0x8a,
    ];
    let hello_gzip = [
        0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0a, 0xf3, 0x48, 0xcd, 0xc9, 0xc9,
        0xd7, 0x51, 0x28, 0xcf, 0x2f, 0xca, 0x49, 0x51, 0x04, 0x00, 0xe6, 0xc6, 0xe6, 0xeb, 0x0d,
        0x00, 0x00, 0x00,
    ];
    assert_eq!(decompress_raw(&hello_raw), Ok(b"Hello, world!".to_vec()));
    assert_eq!(decompress_zlib(&hello_zlib), Ok(b"Hello, world!".to_vec()));
    assert_eq!(decompress_gzip(&hello_gzip), Ok(b"Hello, world!".to_vec()));

    let digits_zlib = [
        0x78, 0x9c, 0x33, 0x34, 0x32, 0x36, 0x31, 0x35, 0x33, 0xb7, 0xb0, 0x04, 0x00, 0x09, 0x1e,
        0x01, 0xde,
    ];
    assert_eq!(decompress_zlib(&digits_zlib), Ok(b"123456789".to_vec()));
}

#[test]
fn round_trip_all_levels_and_patterns() {
    let mut dist32768 = prng_bytes(32_768, 0xdead);
    let tail = dist32768[..4096].to_vec();
    dist32768.extend_from_slice(&tail);

    let dist2: Vec<u8> = b"AB".iter().copied().cycle().take(12_345).collect();
    let dist3: Vec<u8> = b"XYZ".iter().copied().cycle().take(12_346).collect();
    let ascii: Vec<u8> = b"The quick brown fox jumps over the lazy dog.\n"
        .iter()
        .copied()
        .cycle()
        .take(9_000)
        .collect();
    let incompressible = prng_bytes(10_000, 0xcafe);
    let multi_block = prng_bytes(270_000, 0xbeef);
    let mut multi_block_mixed = Vec::with_capacity(280_000);
    for i in 0..7 {
        multi_block_mixed.extend_from_slice(&prng_bytes(20_000, i as u64 + 1));
        multi_block_mixed.extend_from_slice(&vec![(i as u8).wrapping_mul(37); 20_000]);
    }

    // Skewed byte distribution with 256 symbols to exercise dynamic Huffman trees & height limiting.
    let mut skewed = Vec::new();
    for sym in 0u8..=255 {
        let count = if sym < 200 {
            1
        } else {
            1usize << ((sym - 200) / 4).min(10)
        };
        skewed.extend(std::iter::repeat_n(sym, count));
    }

    let cases: &[(&str, Vec<u8>)] = &[
        ("empty", Vec::new()),
        ("one", vec![42]),
        ("two", vec![1, 2]),
        ("three_same", vec![7, 7, 7]),
        ("ascii", ascii),
        ("rle_dist1", vec![0x55; 65_537]),
        ("rle_dist2", dist2),
        ("rle_dist3", dist3),
        ("dist_32768", dist32768),
        ("incompressible", incompressible),
        ("skewed", skewed),
    ];

    let mut c_scratch = DeflateScratch::new();
    let mut d_scratch = InflateScratch::new();
    let mut packed = Vec::new();
    let mut restored = Vec::new();

    for level in 0u8..=9 {
        for (name, input) in cases {
            packed.clear();
            restored.clear();
            compress_raw_with_scratch(input, level, &mut packed, &mut c_scratch);
            let consumed =
                decompress_raw_with_scratch(&packed, &mut restored, input.len(), &mut d_scratch)
                    .unwrap_or_else(|e| panic!("raw {name} level={level}: {e}"));
            assert_eq!(consumed, packed.len(), "raw consumed {name} level={level}");
            assert_eq!(&restored, input, "raw mismatch {name} level={level}");

            if *name == "incompressible" {
                assert!(
                    packed.len() <= input.len() + 6,
                    "incompressible expanded too much at level={level}: {} vs {}",
                    packed.len(),
                    input.len()
                );
            }
            if *name == "rle_dist1" && level >= 1 {
                assert!(
                    packed.len() < 1_000,
                    "rle_dist1 level={level} compressed to {} bytes",
                    packed.len()
                );
            }

            packed.clear();
            restored.clear();
            compress_zlib_with_scratch(input, level, &mut packed, &mut c_scratch);
            let z_consumed =
                decompress_zlib_with_scratch(&packed, &mut restored, input.len(), &mut d_scratch)
                    .unwrap_or_else(|e| panic!("zlib {name} level={level}: {e}"));
            assert_eq!(z_consumed, packed.len(), "zlib consumed {name} level={level}");
            assert_eq!(&restored, input, "zlib mismatch {name} level={level}");

            packed.clear();
            restored.clear();
            compress_gzip_with_scratch(input, level, &mut packed, &mut c_scratch);
            let g_consumed =
                decompress_gzip_with_scratch(&packed, &mut restored, input.len(), &mut d_scratch)
                    .unwrap_or_else(|e| panic!("gzip {name} level={level}: {e}"));
            assert_eq!(g_consumed, packed.len(), "gzip consumed {name} level={level}");
            assert_eq!(&restored, input, "gzip mismatch {name} level={level}");
        }
    }

    // Large >256 KiB multi-block payloads across stored, fast, default, and max levels.
    for level in [0u8, 1, 6, 9] {
        for payload in [&multi_block, &multi_block_mixed] {
            let z = compress_zlib(payload, level);
            assert_eq!(decompress_zlib(&z).unwrap(), *payload);
        }
    }

    // Levels > 9 clamp cleanly to 9.
    assert_eq!(
        compress_raw(b"hello hello hello", 255),
        compress_raw(b"hello hello hello", 9)
    );

    // Clear preserves correctness on reused scratch.
    c_scratch.clear();
    d_scratch.clear();
    packed.clear();
    restored.clear();
    compress_raw_with_scratch(b"scratch reuse check!", 6, &mut packed, &mut c_scratch);
    decompress_raw_with_scratch(&packed, &mut restored, 64, &mut d_scratch).unwrap();
    assert_eq!(&restored, b"scratch reuse check!");

    // Convenience append helpers preserve existing prefix bytes.
    let mut pref = b"PRE:".to_vec();
    compress_raw_into(b"payload", 6, &mut pref);
    let mut out = b"OUT:".to_vec();
    let n = decompress_raw_into(&pref[4..], &mut out, 64).unwrap();
    assert_eq!(n, pref.len() - 4);
    assert_eq!(&out, b"OUT:payload");
}

#[test]
fn decompresses_real_repo_assets() {
    let assets: &[(&str, &[u8], usize, &[u8; 4], u32)] = &[
        (
            "Inter-Regular.ttf.deflate",
            include_bytes!("../../rune-text-fonts/assets/Inter-Regular.ttf.deflate"),
            411_640,
            &[0x00, 0x01, 0x00, 0x00],
            0x8c2b_41a6,
        ),
        (
            "Inter-Medium.ttf.deflate",
            include_bytes!("../../rune-text-fonts/assets/Inter-Medium.ttf.deflate"),
            417_300,
            &[0x00, 0x01, 0x00, 0x00],
            0x0b6a_507a,
        ),
        (
            "Inter-SemiBold.ttf.deflate",
            include_bytes!("../../rune-text-fonts/assets/Inter-SemiBold.ttf.deflate"),
            419_744,
            &[0x00, 0x01, 0x00, 0x00],
            0xb7fd_6f76,
        ),
        (
            "ratex-math.wasm.deflate",
            include_bytes!("../../rune-kit-core/assets/math/ratex-math.wasm.deflate"),
            809_586,
            b"\0asm",
            0x620f_61ad,
        ),
    ];

    let mut scratch = InflateScratch::new();
    let mut out = Vec::new();
    for (name, packed, want_len, want_magic, want_crc) in assets {
        out.clear();
        let consumed = decompress_raw_with_scratch(packed, &mut out, 1_048_576, &mut scratch)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(consumed, packed.len(), "{name} consumed");
        assert_eq!(out.len(), *want_len, "{name} len");
        assert_eq!(&out[..4], *want_magic, "{name} magic");
        assert_eq!(crc32(&out), *want_crc, "{name} crc32");
    }

    // Round-trip the real decompressed Inter-Regular TTF through our compressor at level 6.
    let inter = decompress_raw(assets[0].1).unwrap();
    let repacked = compress_raw(&inter, 6);
    assert!(
        repacked.len() < 230_000,
        "Inter-Regular repacked unexpectedly large: {} bytes",
        repacked.len()
    );
    assert_eq!(decompress_raw(&repacked).unwrap(), inter);
}

#[test]
fn gzip_optional_headers_and_concatenated_members() {
    let payload1 = b"first member payload repeated repeated repeated";
    let payload2 = b"";
    let payload3 = b"third member payload!";

    // Member 1 with FEXTRA | FNAME | FCOMMENT | FHCRC.
    let mut m1 = vec![0x1f, 0x8b, 0x08, 0x02 | 0x04 | 0x08 | 0x10, 1, 2, 3, 4, 0, 3];
    let extra = b"rune-extra";
    m1.extend_from_slice(&(extra.len() as u16).to_le_bytes());
    m1.extend_from_slice(extra);
    m1.extend_from_slice(b"hello.txt\0");
    m1.extend_from_slice(b"a header comment\0");
    let hcrc_pos = m1.len();
    let hcrc = (crc32(&m1) & 0xffff) as u16;
    m1.extend_from_slice(&hcrc.to_le_bytes());
    m1.extend_from_slice(&compress_raw(payload1, 6));
    m1.extend_from_slice(&crc32(payload1).to_le_bytes());
    m1.extend_from_slice(&(payload1.len() as u32).to_le_bytes());

    let mut bad_hcrc = m1.clone();
    bad_hcrc[hcrc_pos] ^= 0x01;
    assert_eq!(decompress_gzip(&bad_hcrc), Err(DeflateError::InvalidHeader));

    let mut concat = m1;
    concat.extend_from_slice(&compress_gzip(payload2, 1));
    concat.extend_from_slice(&compress_gzip(payload3, 9));

    let mut expected = Vec::new();
    expected.extend_from_slice(payload1);
    expected.extend_from_slice(payload2);
    expected.extend_from_slice(payload3);
    assert_eq!(decompress_gzip(&concat).unwrap(), expected);

    // Stream variant stops cleanly at non-gzip trailing bytes while strict variant rejects them.
    let mut with_tail = concat.clone();
    with_tail.extend_from_slice(b"TAIL");
    assert_eq!(decompress_gzip(&with_tail), Err(DeflateError::TrailingData));

    let mut out = Vec::new();
    let mut scratch = InflateScratch::new();
    let consumed =
        decompress_gzip_stream_with_scratch(&with_tail, 0, &mut out, 1024, &mut scratch).unwrap();
    assert_eq!(consumed, concat.len());
    assert_eq!(out, expected);

    // Limit applies cumulatively across concatenated members.
    assert!(matches!(
        decompress_gzip_limit(&concat, payload1.len() + 1),
        Err(DeflateError::OutputLimitExceeded { .. })
    ));
}

#[test]
fn rejects_bombs_truncations_and_corrupt_streams() {
    // 1. Decompression bomb capped mid-stream.
    let bomb = build_fixed_zero_bomb(100_000);
    assert_eq!(decompress_raw(&bomb).unwrap().len(), 100_000);
    let err = decompress_raw_limit(&bomb, 1_024).unwrap_err();
    assert!(matches!(
        err,
        DeflateError::OutputLimitExceeded { needed: Some(n) } if n > 1_024
    ));

    // Stored block exceeding limit.
    let stored = compress_raw(&vec![1u8; 2_000], 0);
    assert_eq!(
        decompress_raw_limit(&stored, 1_000),
        Err(DeflateError::OutputLimitExceeded {
            needed: Some(2_000)
        })
    );

    // Pre-allocated Vec with capacity > max_output_bytes still enforces max_output_bytes.
    let mut out = Vec::with_capacity(4_096);
    assert!(matches!(
        inflate_raw_stream(&bomb, 0, &mut out, 512),
        Err(DeflateError::OutputLimitExceeded { .. })
    ));

    // 2. Truncations of every length on valid raw, zlib, and gzip streams.
    let sample = b"truncate every single prefix of this compressed stream!";
    let raw = compress_raw(sample, 6);
    for cut in 0..raw.len() {
        assert!(decompress_raw(&raw[..cut]).is_err(), "raw cut={cut}");
    }
    let zl = compress_zlib(sample, 6);
    for cut in 0..zl.len() {
        assert!(decompress_zlib(&zl[..cut]).is_err(), "zlib cut={cut}");
    }
    let gz = compress_gzip(sample, 6);
    for cut in 0..gz.len() {
        assert!(decompress_gzip(&gz[..cut]).is_err(), "gzip cut={cut}");
    }

    // 3. Reserved BTYPE = 0b11.
    assert_eq!(
        decompress_raw(&[0b0000_0111]),
        Err(DeflateError::InvalidBlockType)
    );

    // 4. Bad stored LEN != !NLEN.
    assert_eq!(
        decompress_raw(&[0x01, 0x02, 0x00, 0x00, 0x00, b'a', b'b']),
        Err(DeflateError::InvalidStoredLength)
    );

    // 5. Reserved length symbol 286 in fixed Huffman (8-bit code 11000110).
    let mut p = BitPacker::new();
    p.push(1, 1);
    p.push(1, 2);
    p.push_msb(0b1100_0110, 8);
    assert_eq!(decompress_raw(&p.finish()), Err(DeflateError::InvalidSymbol));

    // 6. Reserved distance symbol 30 in fixed Huffman (5-bit code 11110).
    let mut p = BitPacker::new();
    p.push(1, 1);
    p.push(1, 2);
    p.push_msb(0b0011_0000, 8);
    p.push_msb(0b000_0001, 7);
    p.push_msb(30, 5);
    assert_eq!(decompress_raw(&p.finish()), Err(DeflateError::InvalidSymbol));

    // 7. Distance past start of output.
    let mut p = BitPacker::new();
    p.push(1, 1);
    p.push(1, 2);
    p.push_msb(0b000_0001, 7);
    p.push_msb(0, 5);
    assert_eq!(
        decompress_raw(&p.finish()),
        Err(DeflateError::InvalidDistance)
    );

    // 8. Cross-member back-reference blocked when `out` already holds a prefix.
    let mut p = BitPacker::new();
    p.push(1, 1);
    p.push(1, 2);
    p.push_msb(0b000_0001, 7);
    p.push_msb(0, 5);
    p.push_msb(0, 7);
    let backref = p.finish();
    let mut prefix = b"secret".to_vec();
    assert_eq!(
        inflate_raw_stream(&backref, 0, &mut prefix, 1024),
        Err(DeflateError::InvalidDistance)
    );

    // 9. Dynamic header errors: HLIT > 286, oversubscribed/incomplete CL tree, RLE 16/18 faults.
    let mut p = BitPacker::new();
    p.push(1, 1);
    p.push(2, 2);
    p.push(30, 5); // HLIT = 287
    p.push(0, 5);
    p.push(0, 4);
    assert_eq!(
        decompress_raw(&p.finish()),
        Err(DeflateError::InvalidDynamicHeader)
    );

    // Oversubscribed CL tree: three 1-bit codes.
    let mut p = BitPacker::new();
    p.push(1, 1);
    p.push(2, 2);
    p.push(0, 5);
    p.push(0, 5);
    p.push(0, 4);
    p.push(1, 3);
    p.push(1, 3);
    p.push(1, 3);
    p.push(0, 3);
    assert_eq!(
        decompress_raw(&p.finish()),
        Err(DeflateError::InvalidHuffmanTree)
    );

    // Incomplete CL tree: one 1-bit code.
    let mut p = BitPacker::new();
    p.push(1, 1);
    p.push(2, 2);
    p.push(0, 5);
    p.push(0, 5);
    p.push(0, 4);
    p.push(1, 3);
    p.push(0, 3);
    p.push(0, 3);
    p.push(0, 3);
    assert_eq!(
        decompress_raw(&p.finish()),
        Err(DeflateError::InvalidHuffmanTree)
    );

    // Symbol 16 repeat at index 0 (no previous code length).
    let mut p = BitPacker::new();
    p.push(1, 1);
    p.push(2, 2);
    p.push(0, 5);
    p.push(0, 5);
    p.push(0, 4);
    p.push(1, 3); // sym 16 -> code 0
    p.push(0, 3); // sym 17 -> 0
    p.push(1, 3); // sym 18 -> code 1
    p.push(0, 3); // sym 0 -> 0
    p.push(0, 1); // emit sym 16
    assert_eq!(
        decompress_raw(&p.finish()),
        Err(DeflateError::InvalidDynamicHeader)
    );

    // Dynamic block missing EOB (all 258 lengths zero).
    let mut p = BitPacker::new();
    p.push(1, 1);
    p.push(2, 2);
    p.push(0, 5);
    p.push(0, 5);
    p.push(0, 4);
    p.push(0, 3);
    p.push(0, 3);
    p.push(1, 3); // sym 18 -> code 1
    p.push(1, 3); // sym 0 -> code 0
    p.push(1, 1);
    p.push(127, 7); // 138 zeros
    p.push(1, 1);
    p.push(109, 7); // 120 zeros (total 258)
    assert_eq!(
        decompress_raw(&p.finish()),
        Err(DeflateError::InvalidHuffmanTree)
    );

    // RLE repeat overflow past HLIT + HDIST.
    let mut p = BitPacker::new();
    p.push(1, 1);
    p.push(2, 2);
    p.push(0, 5);
    p.push(0, 5);
    p.push(0, 4);
    p.push(0, 3);
    p.push(0, 3);
    p.push(1, 3);
    p.push(1, 3);
    p.push(1, 1);
    p.push(127, 7);
    p.push(1, 1);
    p.push(127, 7);
    assert_eq!(
        decompress_raw(&p.finish()),
        Err(DeflateError::InvalidDynamicHeader)
    );

    // 10. Empty-block flood rejected.
    let mut p = BitPacker::new();
    for _ in 0..70 {
        p.push(0b010, 10);
    }
    p.push(0b011, 10);
    assert_eq!(decompress_raw(&p.finish()), Err(DeflateError::TooManyBlocks));

    // 11. Zlib header/checksum/FDICT/trailing/limit checks.
    assert_eq!(
        decompress_zlib(&[0x78, 0x9d, 0x03, 0x00, 0, 0, 0, 1]),
        Err(DeflateError::InvalidHeader)
    );
    assert_eq!(
        decompress_zlib(&[0x88, 0x06, 0x03, 0x00, 0, 0, 0, 1]),
        Err(DeflateError::InvalidHeader)
    );
    // FDICT = 1 with valid FCHECK (0x78bb % 31 == 0).
    assert_eq!(
        decompress_zlib(&[0x78, 0xbb, 0, 0, 0, 1]),
        Err(DeflateError::UnsupportedPresetDict)
    );
    assert_eq!(
        decompress_zlib(&[0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x02]),
        Err(DeflateError::ChecksumMismatch)
    );
    assert_eq!(
        decompress_zlib(&[0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01, 0x99]),
        Err(DeflateError::TrailingData)
    );
    assert!(matches!(
        decompress_zlib_limit(&compress_zlib(b"hello world", 6), 5),
        Err(DeflateError::OutputLimitExceeded { .. })
    ));

    // 12. Gzip header/CRC/ISIZE/flood checks.
    assert_eq!(decompress_gzip(&[]), Err(DeflateError::UnexpectedEof));
    let mut bad_gz = compress_gzip(b"abc", 6);
    bad_gz[3] = 0x20;
    assert_eq!(decompress_gzip(&bad_gz), Err(DeflateError::InvalidHeader));

    let mut bad_crc = compress_gzip(b"abc", 6);
    let n = bad_crc.len();
    bad_crc[n - 8] ^= 0xff;
    assert_eq!(decompress_gzip(&bad_crc), Err(DeflateError::ChecksumMismatch));

    let mut bad_isize = compress_gzip(b"abc", 6);
    let n = bad_isize.len();
    bad_isize[n - 4] ^= 0x01;
    assert_eq!(decompress_gzip(&bad_isize), Err(DeflateError::LengthMismatch));

    let empty_m = compress_gzip(b"", 6);
    let mut flood = Vec::new();
    for _ in 0..70 {
        flood.extend_from_slice(&empty_m);
    }
    assert_eq!(decompress_gzip(&flood), Err(DeflateError::TooManyBlocks));

    let mut buf = Vec::new();
    assert_eq!(
        inflate_raw_stream(&[0x03, 0x00], 3, &mut buf, 16),
        Err(DeflateError::UnexpectedEof)
    );
}

#[test]
fn single_symbol_dynamic_trees_and_empty_dist() {
    // Valid dynamic block with 1 litlen symbol (EOB=256, len 1, code 0) and 0 distance symbols.
    // CL tree: sym 18 -> len 1 (code 0), sym 0 -> len 2 (code 10), sym 1 -> len 2 (code 11).
    let order = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1];
    let build_header = || {
        let mut p = BitPacker::new();
        p.push(1, 1);
        p.push(2, 2);
        p.push(0, 5); // HLIT = 257
        p.push(0, 5); // HDIST = 1
        p.push(14, 4); // HCLEN = 18 (sym 1 sits at index 17)
        for sym in order {
            let len = match sym {
                18 => 1,
                0 | 1 => 2,
                _ => 0,
            };
            p.push(len, 3);
        }
        p.push_msb(0, 1);
        p.push(127, 7); // 138 zeros
        p.push_msb(0, 1);
        p.push(107, 7); // 118 zeros (total 256)
        p.push_msb(0b11, 2); // EOB (256) -> len 1
        p.push_msb(0b10, 2); // dist[0] -> len 0
        p
    };

    let mut ok = build_header();
    ok.push(0, 1); // EOB code 0
    assert_eq!(decompress_raw(&ok.finish()), Ok(Vec::new()));

    let mut bad = build_header();
    bad.push(1, 1); // unassigned code 1 in 1-symbol tree
    assert_eq!(
        decompress_raw(&bad.finish()),
        Err(DeflateError::InvalidHuffmanTree)
    );

    // Incomplete litlen tree with 2 symbols both of length 2 (Kraft = 0.5 < 1) must be rejected.
    let mut inc = BitPacker::new();
    inc.push(1, 1);
    inc.push(2, 2);
    inc.push(0, 5); // HLIT = 257
    inc.push(0, 5); // HDIST = 1
    inc.push(13, 4); // HCLEN = 17 (sym 2 sits at index 15, sym 14 at 16)
    for &sym in &order[..17] {
        let len = match sym {
            18 => 1,
            0 | 2 => 2,
            _ => 0,
        };
        inc.push(len, 3);
    }
    inc.push_msb(0b11, 2); // lit 0 -> len 2
    inc.push_msb(0, 1);
    inc.push(127, 7); // 138 zeros
    inc.push_msb(0, 1);
    inc.push(106, 7); // 117 zeros (total 255 zeros -> now at index 256)
    inc.push_msb(0b11, 2); // EOB (256) -> len 2
    inc.push_msb(0b10, 2); // dist[0] -> len 0
    assert_eq!(
        decompress_raw(&inc.finish()),
        Err(DeflateError::InvalidHuffmanTree)
    );

    // Shuffled Fibonacci-weighted literals (unconstrained depth > 15) force 15-bit height limiting
    // on encode and two-level overflow subtable lookups on decode.
    let mut fib = Vec::new();
    let (mut a, mut b) = (1usize, 1usize);
    for sym in 0u8..20 {
        fib.extend(std::iter::repeat_n(sym, a));
        let next = a + b;
        a = b;
        b = next;
    }
    let mut seed = 0x517c_c1b7_2722_0a95u64;
    for i in (1..fib.len()).rev() {
        seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let j = (seed as usize) % (i + 1);
        fib.swap(i, j);
    }
    let packed = compress_raw(&fib, 6);
    assert_eq!(decompress_raw(&packed).unwrap(), fib);
}

#[cfg(feature = "std")]
#[test]
fn std_read_write_adapters_and_error_display() {
    use rune_deflate::{Decoder, Encoder, Format};
    use std::io::{Cursor, Read, Write};

    let msg = b"streaming adapter round-trip across raw, zlib, and gzip!".repeat(200);
    for fmt in [Format::Raw, Format::Zlib, Format::Gzip] {
        let mut enc = Encoder::new(Vec::new(), fmt, 6);
        for chunk in msg.chunks(137) {
            enc.write_all(chunk).unwrap();
        }
        let wire = enc.finish().unwrap();

        let mut dec = Decoder::with_limit(Cursor::new(&wire), fmt, msg.len());
        let mut out = Vec::new();
        let mut buf = [0u8; 73];
        loop {
            let n = dec.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        assert_eq!(out, msg, "format={fmt:?}");

        let mut capped = Decoder::with_limit(Cursor::new(&wire), fmt, msg.len() - 1);
        let mut discard = Vec::new();
        assert!(capped.read_to_end(&mut discard).is_err());
    }

    let mut wire = Vec::new();
    {
        let mut enc = Encoder::new(&mut wire, Format::Zlib, 4);
        enc.write_all(b"flush-on-drop").unwrap();
    }
    assert_eq!(decompress_zlib(&wire).unwrap(), b"flush-on-drop");

    let io_err: std::io::Error = DeflateError::UnexpectedEof.into();
    assert_eq!(io_err.kind(), std::io::ErrorKind::UnexpectedEof);
    assert!(!format!("{}", DeflateError::OutputLimitExceeded { needed: Some(42) }).is_empty());
    assert!(!format!("{}", DeflateError::OutputLimitExceeded { needed: None }).is_empty());
}